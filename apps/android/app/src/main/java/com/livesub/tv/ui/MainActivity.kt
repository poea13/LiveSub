package com.livesub.tv.ui

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Parcelable
import android.os.StrictMode
import android.provider.Settings
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.lifecycleScope
import androidx.recyclerview.widget.LinearLayoutManager
import androidx.recyclerview.widget.RecyclerView
import com.livesub.tv.R
import com.livesub.tv.media.AudioTrackExtractor
import com.livesub.tv.media.EmbeddedSubtitleProbeResult
import com.livesub.tv.media.EmbeddedSubtitleProber
import com.livesub.tv.media.ExistingSubtitleMatch
import com.livesub.tv.media.GeneratedSubtitleRecord
import com.livesub.tv.media.InstalledPlayer
import com.livesub.tv.media.MediaItem
import com.livesub.tv.media.PlaybackMode
import com.livesub.tv.media.PlaybackPrefs
import com.livesub.tv.media.PlayerManager
import com.livesub.tv.media.SafStorageHelper
import com.livesub.tv.media.StorageScanner
import com.livesub.tv.media.SubtitleIndexStore
import com.livesub.tv.media.SubtitleState
import com.livesub.tv.media.WriteMethod
import com.livesub.tv.protocol.DiscoveredNode
import com.livesub.tv.protocol.LanNodeDiscoverer
import com.livesub.tv.protocol.LanStreamServer
import com.livesub.tv.protocol.SUBNODE_HTTP_PORT
import com.livesub.tv.protocol.SubNodeClient
import com.livesub.tv.protocol.sidecarZhSrtName
import com.livesub.tv.service.BatchQueueItem
import com.livesub.tv.service.BatchQueueRequest
import com.livesub.tv.service.QueueEvent
import com.livesub.tv.service.QueueItemStatus
import com.livesub.tv.service.QueueSnapshot
import com.livesub.tv.service.SubtitleQueueManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.net.Inet4Address
import java.net.NetworkInterface
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

class MainActivity : AppCompatActivity() {

    private sealed class PendingSafAction {
        abstract val targetDir: File

        data class MoveFallback(
            override val targetDir: File,
            val videoFile: File,
            val fallbackSrt: File,
            val reopenCompletion: Boolean
        ) : PendingSafAction()

        data class MoveAllFallbacks(
            override val targetDir: File,
            val records: List<GeneratedSubtitleRecord>
        ) : PendingSafAction()

        data class ContinueBatchEnqueue(
            override val targetDir: File,
            val node: DiscoveredNode,
            val videos: List<File>,
            val allowDirect: Boolean,
            val playAfterVideo: File?
        ) : PendingSafAction()
    }

    private lateinit var discoverer: LanNodeDiscoverer
    private val client = SubNodeClient()

    private lateinit var tvNodeStatus: TextView
    private lateinit var tvPath: TextView
    private lateinit var tvEmpty: TextView
    private lateinit var rvFiles: RecyclerView
    private lateinit var tvJobTitle: TextView
    private lateinit var tvJobDetail: TextView
    private lateinit var progressBar: ProgressBar
    private lateinit var btnPlay: Button
    private lateinit var btnLocateSrt: Button
    private lateinit var btnPermission: Button
    private lateinit var btnBatch: Button
    private lateinit var btnHistory: Button
    private lateinit var btnPlayMode: Button
    private lateinit var btnDirectSettings: Button
    private lateinit var btnUpdate: Button
    private lateinit var btnUp: Button
    private lateinit var btnRoots: Button

    private val items = mutableListOf<MediaItem>()
    private lateinit var adapter: MediaAdapter

    private var activeNode: DiscoveredNode? = null
    private var currentDir: File? = null
    private var lastVideoFile: File? = null
    private var lastSrtFile: File? = null
    private var lastCompletedItem: BatchQueueItem? = null
    private val navHistory = ArrayDeque<File>()
    private var cachedRoots: List<File> = emptyList()
    private var hasAutoEnteredSingleRoot = false
    private var lastBackPressMs: Long = 0L
    private var isActivityResumed = false
    private var pendingSafAction: PendingSafAction? = null
    private var pendingSafVolumeRoot: File? = null
    private var pendingAllFilesAction: PendingSafAction? = null
    private var lastQueueSnapshot: QueueSnapshot = QueueSnapshot()

    private val prefs by lazy { getSharedPreferences(PREFS_NAME, MODE_PRIVATE) }

    private val safTreeLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val action = pendingSafAction
        val volRoot = pendingSafVolumeRoot
        pendingSafAction = null
        pendingSafVolumeRoot = null

        if (result.resultCode != Activity.RESULT_OK || result.data?.data == null) {
            Toast.makeText(this, "已取消外置盘写入授权", Toast.LENGTH_SHORT).show()
            if (action is PendingSafAction.ContinueBatchEnqueue) {
                promptFallbackAfterSafDenied(action)
            }
            return@registerForActivityResult
        }

        val uri = SafStorageHelper.persistGrantedTreeUri(
            context = this,
            data = result.data,
            targetDir = action?.targetDir,
            volumeRoot = volRoot
        )
        if (uri == null) {
            Toast.makeText(this, "未能保存目录授权，请重试", Toast.LENGTH_LONG).show()
            return@registerForActivityResult
        }
        Toast.makeText(this, "✓ 已获得该磁盘的永久写入授权", Toast.LENGTH_SHORT).show()

        when (action) {
            is PendingSafAction.MoveFallback -> {
                moveSingleFallbackAndRefresh(
                    videoFile = action.videoFile,
                    fallbackSrt = action.fallbackSrt,
                    reopenCompletion = action.reopenCompletion
                )
            }
            is PendingSafAction.MoveAllFallbacks -> {
                moveAllFallbacksAndReport(action.records)
            }
            is PendingSafAction.ContinueBatchEnqueue -> {
                performBatchEnqueue(
                    node = action.node,
                    videos = action.videos,
                    allowDirect = action.allowDirect,
                    playAfterVideo = action.playAfterVideo
                )
            }
            null -> Unit
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Allow file:// URIs when handing local disk videos to Zidoo / OEM hardware players.
        StrictMode.setVmPolicy(StrictMode.VmPolicy.Builder().build())
        setContentView(R.layout.activity_main)

        tvNodeStatus = findViewById(R.id.tvNodeStatus)
        tvPath = findViewById(R.id.tvPath)
        tvEmpty = findViewById(R.id.tvEmpty)
        rvFiles = findViewById(R.id.rvFiles)
        tvJobTitle = findViewById(R.id.tvJobTitle)
        tvJobDetail = findViewById(R.id.tvJobDetail)
        progressBar = findViewById(R.id.progressBar)
        btnPlay = findViewById(R.id.btnPlay)
        btnLocateSrt = findViewById(R.id.btnLocateSrt)
        btnPermission = findViewById(R.id.btnPermission)
        btnBatch = findViewById(R.id.btnBatch)
        btnHistory = findViewById(R.id.btnHistory)
        btnPlayMode = findViewById(R.id.btnPlayMode)
        btnDirectSettings = findViewById(R.id.btnDirectSettings)
        btnUpdate = findViewById(R.id.btnUpdate)
        btnUp = findViewById(R.id.btnUp)
        btnRoots = findViewById(R.id.btnRoots)

        adapter = MediaAdapter(
            data = items,
            onClick = { item -> onItemSelected(item) },
            onLongClick = { item -> onItemLongPressed(item) }
        )
        adapter.setHasStableIds(true)
        rvFiles.layoutManager = LinearLayoutManager(this)
        rvFiles.itemAnimator = null
        rvFiles.adapter = adapter

        btnUp.setOnClickListener { navigateUp() }
        btnRoots.setOnClickListener { showStorageRoots(rescan = true) }
        btnBatch.setOnClickListener { showBatchQueueDialog() }
        btnHistory.setOnClickListener { showGeneratedHistoryDialog() }
        btnPlayMode.setOnClickListener { showPlaybackSettingsDialog() }
        btnDirectSettings.setOnClickListener { showDirectModeSettingsDialog() }
        btnUpdate.setOnClickListener { showUpdateAndAnnouncementDialog(autoCheck = false) }
        refreshPlayModeButton()
        refreshDirectModeButton()

        findViewById<Button>(R.id.btnRescan).setOnClickListener {
            tvNodeStatus.text = "正在扫描局域网算力节点 (UDP 18768)..."
            discoverer.triggerRescan(lifecycleScope)
        }
        findViewById<Button>(R.id.btnManualIp).setOnClickListener { showManualIpDialog() }
        btnPermission.setOnClickListener {
            if (hasLegacyReadWritePermission() &&
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                !Environment.isExternalStorageManager()
            ) {
                val targetDir = currentDir ?: cachedRoots.firstOrNull() ?: Environment.getExternalStorageDirectory()
                showAlternativeWritePermissionDialog(targetDir, action = null)
            } else {
                requestStoragePermission()
            }
        }
        btnLocateSrt.setOnClickListener {
            val target = lastSrtFile
            if (target != null && target.exists()) {
                navigateToFile(target)
            } else {
                Toast.makeText(this, "未找到已生成的字幕文件", Toast.LENGTH_SHORT).show()
            }
        }
        btnPlay.setOnClickListener {
            lastVideoFile?.let { launchExternalPlayer(it) }
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (navigateUp()) return
                val now = System.currentTimeMillis()
                if (now - lastBackPressMs < 2000L) {
                    finish()
                } else {
                    lastBackPressMs = now
                    Toast.makeText(this@MainActivity, "再按一次返回键退出 LiveSub TV", Toast.LENGTH_SHORT).show()
                }
            }
        })

        discoverer = LanNodeDiscoverer(this)
        discoverer.start(lifecycleScope)
        lifecycleScope.launch {
            discoverer.nodes.collect { list ->
                if (list.isNotEmpty()) {
                    val chosen = activeNode?.let { cur -> list.find { it.beacon.nodeId == cur.beacon.nodeId } }
                        ?: list.first()
                    activeNode = chosen
                    SubtitleQueueManager.activeNode = chosen
                    val newText = "已连接：${chosen.summaryLabel()}"
                    if (tvNodeStatus.text.toString() != newText) {
                        tvNodeStatus.text = newText
                        tvNodeStatus.setTextColor(ContextCompat.getColor(this@MainActivity, R.color.accent_green))
                    }
                } else if (activeNode == null) {
                    val waitText = "正在自动探测局域网 PC / 手机算力节点 (UDP 18768)..."
                    if (tvNodeStatus.text.toString() != waitText) {
                        tvNodeStatus.text = waitText
                        tvNodeStatus.setTextColor(ContextCompat.getColor(this@MainActivity, R.color.accent_amber))
                    }
                }
            }
        }

        observeQueue()
        refreshStorageState()
        if (!hasLegacyReadWritePermission()) {
            requestStoragePermission()
        }
        rvFiles.post { maybeShowReleaseAnnouncementOnce() }
    }

    override fun onResume() {
        super.onResume()
        isActivityResumed = true
        refreshStorageState()
        renderQueueSnapshot(SubtitleQueueManager.snapshot.value)
        val pending = pendingAllFilesAction
        if (pending != null) {
            lifecycleScope.launch {
                val hasAccess = withContext(Dispatchers.IO) {
                    (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && Environment.isExternalStorageManager()) ||
                        SafStorageHelper.canWriteToDir(this@MainActivity, pending.targetDir)
                }
                if (hasAccess && pendingAllFilesAction === pending) {
                    pendingAllFilesAction = null
                    Toast.makeText(this@MainActivity, "✓ 已检测到写入权限，正在自动执行操作...", Toast.LENGTH_SHORT).show()
                    executePendingWriteAction(pending)
                }
            }
        }
    }

    override fun onPause() {
        isActivityResumed = false
        super.onPause()
    }

    override fun onDestroy() {
        discoverer.stop()
        super.onDestroy()
    }

    private fun observeQueue() {
        lifecycleScope.launch {
            SubtitleQueueManager.snapshot.collect { snap ->
                lastQueueSnapshot = snap
                renderQueueSnapshot(snap)
            }
        }

        lifecycleScope.launch {
            SubtitleQueueManager.events.collect { event ->
                when (event) {
                    is QueueEvent.ItemCompleted -> {
                        val done = event.item
                        lastCompletedItem = done
                        lastSrtFile = done.savedSrtPath?.let { File(it) }
                        if (!done.isSubtitle) {
                            lastVideoFile = done.file
                        }
                        currentDir?.let { refreshCurrentDirInPlace(it) }
                        if (event.remainingPending == 0 && isActivityResumed) {
                            showJobCompletionDialog(done)
                        } else {
                            val tag = if (done.inSameDir) "已写入同目录" else "已暂存"
                            Toast.makeText(
                                this@MainActivity,
                                "✓ ${done.displayName} 完成（$tag，剩余 ${event.remainingPending} 集）",
                                Toast.LENGTH_SHORT
                            ).show()
                        }
                    }
                    is QueueEvent.ItemNeedsDirectConfirm -> {
                        val node = activeNode ?: SubtitleQueueManager.activeNode
                        if (node != null && isActivityResumed) {
                            showLargeFileDirectPrompt(
                                node = node,
                                file = event.item.file,
                                displayName = event.item.displayName,
                                isSubtitle = event.item.isSubtitle,
                                forceRegenerate = event.item.forceRegenerate,
                                reason = event.reason,
                                fileSizeBytes = event.fileSizeBytes
                            )
                        }
                    }
                    is QueueEvent.ItemReadDenied -> {
                        if (isActivityResumed) {
                            showReadDeniedDialog(event.item.file)
                        }
                    }
                }
            }
        }
    }

    private fun renderQueueSnapshot(snap: QueueSnapshot) {
        val pending = snap.items.count { it.status == QueueItemStatus.PENDING }
        val running = snap.items.firstOrNull { it.status == QueueItemStatus.RUNNING }
        val activeTotal = pending + (if (running != null) 1 else 0)
        val doneCount = snap.items.count { it.status == QueueItemStatus.DONE }
        val failedCount = snap.items.count { it.status == QueueItemStatus.FAILED }

        val (batchText, batchColorRes) = when {
            activeTotal > 0 -> "队列 $activeTotal" to R.color.accent_blue
            failedCount > 0 -> "队列(失败$failedCount)" to R.color.accent_amber
            doneCount > 0 -> "队列 ✓$doneCount" to R.color.accent_green
            else -> "批量队列" to R.color.text_primary
        }
        if (btnBatch.text.toString() != batchText) {
            btnBatch.text = batchText
            btnBatch.setTextColor(ContextCompat.getColor(this, batchColorRes))
        }

        if (running != null) {
            val newTitle = if (pending > 0) {
                "[后台队列 · 剩余 $pending 集] ${running.displayName}"
            } else {
                running.displayName
            }
            if (tvJobTitle.text.toString() != newTitle) tvJobTitle.text = newTitle
            val newProg = running.progress.coerceIn(0, 100)
            if (progressBar.progress != newProg) progressBar.progress = newProg
            if (tvJobDetail.text.toString() != running.detail) tvJobDetail.text = running.detail
            // Keep existing "立即播放 / 定位字幕" buttons visible while background queue runs next episodes
            // so D-Pad focus never snaps back to the top bar.
            val wantLocate = if (lastSrtFile?.exists() == true) View.VISIBLE else View.GONE
            if (btnLocateSrt.visibility != wantLocate) btnLocateSrt.visibility = wantLocate
            val wantPlay = if (lastVideoFile?.exists() == true) View.VISIBLE else View.GONE
            if (btnPlay.visibility != wantPlay) btnPlay.visibility = wantPlay
        } else if (snap.lastCompleted != null) {
            val last = snap.lastCompleted
            lastCompletedItem = last
            lastSrtFile = last.savedSrtPath?.let { File(it) }
            if (!last.isSubtitle) lastVideoFile = last.file
            if (tvJobTitle.text.toString() != last.displayName) tvJobTitle.text = last.displayName
            if (progressBar.progress != 100) progressBar.progress = 100
            if (tvJobDetail.text.toString() != last.detail) tvJobDetail.text = last.detail
            val wantLocate = if (lastSrtFile?.exists() == true) View.VISIBLE else View.GONE
            if (btnLocateSrt.visibility != wantLocate) btnLocateSrt.visibility = wantLocate
            val wantPlay = if (!last.isSubtitle && last.file.exists()) View.VISIBLE else View.GONE
            if (btnPlay.visibility != wantPlay) btnPlay.visibility = wantPlay
        }

        // Only touch RecyclerView when a file's queue status actually changes.
        // Calling notifyDataSetChanged() every 800ms progress tick destroys the focused ViewHolder
        // on Android TV and snaps D-Pad focus back to the top-most button ("队列 1").
        val newQueueStatusMap = snap.items
            .filter { it.status == QueueItemStatus.PENDING || it.status == QueueItemStatus.RUNNING }
            .associate { SafStorageHelper.normalizePath(it.file.absolutePath) to it.status }
        val oldQueueStatusMap = adapter.queueStatusByPath
        if (newQueueStatusMap != oldQueueStatusMap) {
            adapter.queueStatusByPath = newQueueStatusMap
            for (idx in items.indices) {
                val item = items[idx]
                if (item.isParentNav || item.isDirectory) continue
                val key = SafStorageHelper.normalizePath(item.file.absolutePath)
                if (oldQueueStatusMap[key] != newQueueStatusMap[key]) {
                    adapter.notifyItemChanged(idx)
                }
            }
        }
    }

    // ----- Direct stream settings & prompts -----

    private fun isDirectModeEnabled(): Boolean =
        prefs.getBoolean(KEY_DIRECT_MODE, false)

    private fun isAutoPromptLargeEnabled(): Boolean =
        prefs.getBoolean(KEY_AUTO_PROMPT_LARGE, true)

    private fun refreshDirectModeButton() {
        val enabled = isDirectModeEnabled()
        btnDirectSettings.text = if (enabled) "直读: 开" else "直读: 关"
        btnDirectSettings.setTextColor(
            ContextCompat.getColor(this, if (enabled) R.color.accent_green else R.color.text_primary)
        )
    }

    private fun showDirectModeSettingsDialog() {
        val padH = dp(20)
        val padV = dp(12)
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(padH, padV, padH, padV)
        }

        val cbDirect = CheckBox(this).apply {
            text = "开启内置局域网直读模式（免 SMB 配置）"
            isChecked = isDirectModeEnabled()
        }
        val descDirect = TextView(this).apply {
            text = "遇到 AC3/DTS/TrueHD 或 >180MB 大片时，由电脑按需拉取内嵌字幕或音轨，不整部上传。"
            textSize = 12f
            setPadding(padH, 0, 0, padV)
        }
        val cbAutoPrompt = CheckBox(this).apply {
            text = ">180MB 自动探测并弹窗确认"
            isChecked = isAutoPromptLargeEnabled()
        }
        val descAuto = TextView(this).apply {
            text = "未常驻开启直读时，探测到超过 180MB 的视频会自动弹窗询问（绝不后台静默执行）。"
            textSize = 12f
            setPadding(padH, 0, 0, 0)
        }

        container.addView(cbDirect)
        container.addView(descDirect)
        container.addView(cbAutoPrompt)
        container.addView(descAuto)

        AlertDialog.Builder(this)
            .setTitle("大文件局域网直读设置")
            .setView(container)
            .setPositiveButton("保存") { _, _ ->
                prefs.edit()
                    .putBoolean(KEY_DIRECT_MODE, cbDirect.isChecked)
                    .putBoolean(KEY_AUTO_PROMPT_LARGE, cbAutoPrompt.isChecked)
                    .apply()
                refreshDirectModeButton()
                Toast.makeText(
                    this,
                    if (cbDirect.isChecked) "已开启局域网直读模式" else "已关闭常驻直读模式",
                    Toast.LENGTH_SHORT
                ).show()
            }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun showLargeFileDirectPrompt(
        node: DiscoveredNode,
        file: File,
        displayName: String,
        isSubtitle: Boolean,
        forceRegenerate: Boolean,
        reason: String,
        fileSizeBytes: Long
    ) {
        val sizeStr = formatSize(fileSizeBytes)
        if (!isAutoPromptLargeEnabled()) {
            AlertDialog.Builder(this)
                .setTitle("无法本地剥离超大文件")
                .setMessage(
                    "文件：$displayName（$sizeStr）\n" +
                        "原因：$reason，且超过 180 MB 限制。\n\n" +
                        "请点击顶部「直读: 关」开启内置局域网直读模式后重试。"
                )
                .setPositiveButton("打开直读设置") { _, _ -> showDirectModeSettingsDialog() }
                .setNegativeButton("知道了", null)
                .show()
            return
        }

        AlertDialog.Builder(this)
            .setTitle("检测到超大文件，是否开启局域网直读？")
            .setMessage(
                "文件：$displayName（$sizeStr）\n" +
                    "原因：$reason，且超过 180 MB 上传限制。\n\n" +
                    "开启软件内置的「局域网直读模式」后，电脑会按需直读内嵌字幕或音轨，无需整部上传。\n\n" +
                    "出于安全与透明考虑，绝不会后台静默开启。"
            )
            .setPositiveButton("本次开启直读") { _, _ ->
                SubtitleQueueManager.enqueue(
                    this,
                    node,
                    listOf(
                        BatchQueueRequest(
                            file = file,
                            displayName = displayName,
                            isSubtitle = isSubtitle,
                            allowDirectStream = true,
                            forceRegenerate = forceRegenerate
                        )
                    )
                )
            }
            .setNeutralButton("始终开启并继续") { _, _ ->
                prefs.edit().putBoolean(KEY_DIRECT_MODE, true).apply()
                refreshDirectModeButton()
                SubtitleQueueManager.enqueue(
                    this,
                    node,
                    listOf(
                        BatchQueueRequest(
                            file = file,
                            displayName = displayName,
                            isSubtitle = isSubtitle,
                            allowDirectStream = true,
                            forceRegenerate = forceRegenerate
                        )
                    )
                )
            }
            .setNegativeButton("取消") { _, _ ->
                tvJobDetail.text = "已取消：文件超过 180MB 且未开启直读模式"
            }
            .show()
    }

    // ----- Storage & SAF authorization -----

    private fun launchSafAuthorization(targetDir: File, action: PendingSafAction) {
        val intent = SafStorageHelper.buildAuthorizeDiskIntent(this, targetDir)
        if (intent == null) {
            showAlternativeWritePermissionDialog(targetDir, action)
            return
        }

        pendingSafAction = action
        pendingSafVolumeRoot = SafStorageHelper.inferVolumeRoot(targetDir, cachedRoots)
        Toast.makeText(
            this,
            "请在系统弹窗中选择该磁盘根目录并点击「允许访问」",
            Toast.LENGTH_LONG
        ).show()
        runCatching {
            safTreeLauncher.launch(intent)
        }.onFailure {
            pendingSafAction = null
            pendingSafVolumeRoot = null
            showAlternativeWritePermissionDialog(targetDir, action)
        }
    }

    private fun executePendingWriteAction(action: PendingSafAction) {
        when (action) {
            is PendingSafAction.MoveFallback -> {
                moveSingleFallbackAndRefresh(
                    videoFile = action.videoFile,
                    fallbackSrt = action.fallbackSrt,
                    reopenCompletion = action.reopenCompletion
                )
            }
            is PendingSafAction.MoveAllFallbacks -> {
                moveAllFallbacksAndReport(action.records)
            }
            is PendingSafAction.ContinueBatchEnqueue -> {
                performBatchEnqueue(
                    node = action.node,
                    videos = action.videos,
                    allowDirect = action.allowDirect,
                    playAfterVideo = action.playAfterVideo
                )
            }
        }
    }

    private fun probePosixWriteError(targetDir: File): String? {
        return runCatching {
            if (!targetDir.exists() || !targetDir.isDirectory) return "目录不存在或无法访问"
            val probe = File.createTempFile(".livesub_probe_", ".tmp", targetDir)
            probe.delete()
            null
        }.exceptionOrNull()?.message
    }

    private fun openAllFilesOrAppPermissions(action: PendingSafAction?): Boolean {
        if (action != null) pendingAllFilesAction = action
        val guideMsg = "请在「所有文件访问」开启允许，或在「权限 → 文件和媒体」选“始终允许”，返回后将自动移入字幕"

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val appAllFiles = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION).apply {
                data = Uri.parse("package:$packageName")
            }
            if (tryStartActivity(appAllFiles)) {
                Toast.makeText(this, guideMsg, Toast.LENGTH_LONG).show()
                return true
            }
            if (tryStartActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))) {
                Toast.makeText(this, guideMsg, Toast.LENGTH_LONG).show()
                return true
            }
        }

        val details = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
            data = Uri.parse("package:$packageName")
        }
        if (tryStartActivity(details)) {
            Toast.makeText(this, guideMsg, Toast.LENGTH_LONG).show()
            return true
        }

        if (action != null) pendingAllFilesAction = null
        return false
    }

    private fun showAlternativeWritePermissionDialog(targetDir: File, action: PendingSafAction?) {
        lifecycleScope.launch {
            val probeErr = withContext(Dispatchers.IO) { probePosixWriteError(targetDir) }
            if (probeErr == null && action != null) {
                Toast.makeText(this@MainActivity, "✓ 当前目录已可写入，正在继续执行...", Toast.LENGTH_SHORT).show()
                executePendingWriteAction(action)
                return@launch
            }

            if (SafStorageHelper.isReadOnlyFsError(probeErr)) {
                val moveAction = action as? PendingSafAction.MoveFallback
                val header = buildString {
                    append("目标目录：${targetDir.absolutePath}\n")
                    append("底层诊断：$probeErr\n\n")
                    append("该外置盘被电视系统以「只读文件系统（EROFS）」挂载，常见于未内置 NTFS 写驱动的电视盒子，任何应用都无法直接写入该磁盘。\n\n")
                    append("你可以直接点击播放，LiveSub TV 会尝试自动将暂存字幕外挂传给播放器。")
                }
                createVerticalButtonDialog(
                    title = "外置盘为系统只读挂载",
                    headerText = header
                ) { box, dismiss ->
                    var defaultFocus: View? = null
                    if (moveAction != null) {
                        defaultFocus = addDialogButton(
                            box,
                            "▶ 直接播放（自动挂载暂存字幕）",
                            R.color.accent_green,
                            bold = true
                        ) {
                            dismiss()
                            launchExternalPlayer(moveAction.videoFile, moveAction.fallbackSrt)
                        }
                        addDialogButton(box, "📂 导航到暂存字幕目录", R.color.accent_blue) {
                            dismiss()
                            navigateToFile(moveAction.fallbackSrt)
                        }
                    }
                    addDialogButton(box, "关闭") { dismiss() }
                    defaultFocus
                }
                return@launch
            }

            val isAndroid11Plus = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
            val allFilesGranted = isAndroid11Plus && Environment.isExternalStorageManager()
            val allFilesText = when {
                !isAndroid11Plus -> "Android ${Build.VERSION.RELEASE}（无需该开关）"
                allFilesGranted -> "已开启"
                else -> "未开启"
            }
            val moveAction = action as? PendingSafAction.MoveFallback
            val header = buildString {
                append("系统：Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})\n")
                append("所有文件访问：$allFilesText\n")
                append("目标目录：${targetDir.absolutePath}\n")
                if (!probeErr.isNullOrBlank()) {
                    append("底层报错：$probeErr\n")
                }
                append("\n当前电视移除了 SAF 目录选择器，可改用系统「所有文件访问 / 应用权限」或 ADB 一次性放行外置盘写入。")
            }

            createVerticalButtonDialog(
                title = "系统不支持 SAF，改用电视全盘权限",
                headerText = header
            ) { box, dismiss ->
                var defaultFocus: View? = null
                val nodeForSmb = activeNode ?: SubtitleQueueManager.activeNode

                if (nodeForSmb != null &&
                    (action is PendingSafAction.MoveFallback || action is PendingSafAction.MoveAllFallbacks)
                ) {
                    defaultFocus = addDialogButton(
                        box,
                        "🌐 通过电脑 SMB 直写原视频盘（免权限推荐）",
                        R.color.accent_green,
                        bold = true
                    ) {
                        dismiss()
                        executePendingWriteAction(action)
                    }
                }

                val bOpenSettings = addDialogButton(
                    box,
                    "🔓 打开系统「所有文件访问 / 应用权限」设置",
                    R.color.accent_blue,
                    bold = defaultFocus == null && isAndroid11Plus && !allFilesGranted
                ) {
                    dismiss()
                    if (!openAllFilesOrAppPermissions(action)) {
                        showAdbGrantDialog(targetDir, action)
                    }
                }
                if (defaultFocus == null && isAndroid11Plus && !allFilesGranted) {
                    defaultFocus = bOpenSettings
                }

                if (action != null) {
                    val bRetry = addDialogButton(
                        box,
                        "🔄 我已授权，立即重试写入原盘",
                        R.color.accent_green,
                        bold = !isAndroid11Plus || allFilesGranted
                    ) {
                        dismiss()
                        executePendingWriteAction(action)
                    }
                    if (defaultFocus == null) defaultFocus = bRetry
                }

                if (isAndroid11Plus) {
                    addDialogButton(
                        box,
                        "💻 查看电脑 ADB 一键授权命令",
                        R.color.accent_amber
                    ) {
                        dismiss()
                        showAdbGrantDialog(targetDir, action)
                    }
                }

                if (moveAction != null) {
                    addDialogButton(
                        box,
                        "▶ 先直接播放（尝试自动外挂暂存字幕）",
                        R.color.accent_green
                    ) {
                        dismiss()
                        launchExternalPlayer(moveAction.videoFile, moveAction.fallbackSrt)
                    }
                }

                addDialogButton(box, "关闭") { dismiss() }
                defaultFocus
            }
        }
    }

    private fun showAdbGrantDialog(targetDir: File, action: PendingSafAction?) {
        val ip = getDeviceLanIp()
        val cmds = "adb connect $ip:5555\nadb shell appops set $packageName MANAGE_EXTERNAL_STORAGE allow"
        val header = buildString {
            append("如果电视隐藏了「所有文件访问」设置页，请在电视开启「开发者选项 → 网络调试 / ADB 调试」，然后在电脑终端执行以下两行命令（一次授权永久有效）：\n\n")
            append("目标目录：${targetDir.absolutePath}")
        }
        createVerticalButtonDialog(
            title = "电脑 ADB 一键授权命令",
            headerText = header,
            previewText = cmds
        ) { box, dismiss ->
            var defaultFocus: View? = null
            if (action != null) {
                defaultFocus = addDialogButton(
                    box,
                    "🔄 已执行，立即重试移入",
                    R.color.accent_green,
                    bold = true
                ) {
                    dismiss()
                    executePendingWriteAction(action)
                }
            }
            addDialogButton(box, "关闭") { dismiss() }
            defaultFocus
        }
    }

    private fun getDeviceLanIp(): String {
        return runCatching {
            val interfaces = NetworkInterface.getNetworkInterfaces() ?: return "<电视IP>"
            while (interfaces.hasMoreElements()) {
                val nif = interfaces.nextElement()
                if (!nif.isUp || nif.isLoopback) continue
                val addrs = nif.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (addr is Inet4Address && !addr.isLoopbackAddress) {
                        val host = addr.hostAddress
                        if (!host.isNullOrBlank()) return host
                    }
                }
            }
            "<电视IP>"
        }.getOrDefault("<电视IP>")
    }

    private fun moveSingleFallbackAndRefresh(
        videoFile: File,
        fallbackSrt: File,
        reopenCompletion: Boolean
    ) {
        lifecycleScope.launch {
            var res = withContext(Dispatchers.IO) {
                SafStorageHelper.moveFallbackToVideoDir(this@MainActivity, fallbackSrt, videoFile)
            }
            var smbError: String? = null
            if (!res.inSameDir) {
                val node = activeNode ?: SubtitleQueueManager.activeNode
                if (node != null && fallbackSrt.exists()) {
                    val srtText = withContext(Dispatchers.IO) {
                        runCatching { fallbackSrt.readText(Charsets.UTF_8) }.getOrNull()
                    }
                    if (!srtText.isNullOrBlank()) {
                        val tvIp = getDeviceLanIp().takeUnless { it.startsWith("<") }
                        val smbRes = client.requestSmbWriteback(
                            node = node,
                            sourcePath = videoFile.absolutePath,
                            srtText = srtText,
                            tvIp = tvIp
                        )
                        smbRes.onSuccess {
                            val localSidecar = File(videoFile.parentFile, sidecarZhSrtName(videoFile.name))
                            if (!StorageScanner.isSamePath(fallbackSrt, localSidecar)) {
                                runCatching { fallbackSrt.delete() }
                            }
                            res = com.livesub.tv.media.SaveSubtitleResult(
                                file = localSidecar,
                                inSameDir = true,
                                method = WriteMethod.PC_SMB
                            )
                        }.onFailure { err ->
                            smbError = err.message
                        }
                    }
                }
            }

            if (res.inSameDir) {
                SubtitleIndexStore.updateAfterMove(
                    context = this@MainActivity,
                    sourcePath = videoFile.absolutePath,
                    newSrtPath = res.file.absolutePath,
                    inSameDir = true,
                    safUri = res.safUri
                )
                SubtitleQueueManager.markMovedToSameDir(videoFile.absolutePath, res.file, res.method)
                lastSrtFile = res.file
                currentDir?.let { refreshCurrentDirInPlace(it) }
                val okMsg = if (res.method == WriteMethod.PC_SMB) {
                    "✓ 电脑已通过 SMB 将字幕移入原视频盘：${res.file.name}"
                } else {
                    "✓ 已成功写入原视频同目录：${res.file.name}"
                }
                Toast.makeText(this@MainActivity, okMsg, Toast.LENGTH_LONG).show()
                if (reopenCompletion) {
                    val prev = lastCompletedItem
                    val updated = (prev?.takeIf {
                        SafStorageHelper.normalizePath(it.file.absolutePath) ==
                            SafStorageHelper.normalizePath(videoFile.absolutePath)
                    } ?: BatchQueueItem(
                        id = "moved",
                        file = videoFile,
                        displayName = videoFile.name,
                        isSubtitle = false,
                        allowDirectStream = false,
                        status = QueueItemStatus.DONE,
                        progress = 100
                    )).copy(
                        savedSrtPath = res.file.absolutePath,
                        inSameDir = true,
                        writeMethod = res.method,
                        posixError = null,
                        safError = null,
                        detail = okMsg
                    )
                    lastCompletedItem = updated
                    showJobCompletionDialog(updated)
                }
            } else {
                val reasons = buildList {
                    res.posixError?.let { add("本地：$it") }
                    smbError?.let { add("电脑 SMB：$it") }
                    if (isEmpty() && !res.safError.isNullOrBlank()) add(res.safError!!)
                }.joinToString("\n")
                AlertDialog.Builder(this@MainActivity)
                    .setTitle("仍无法写入原视频目录")
                    .setMessage(
                        "目标目录：${videoFile.parentFile?.absolutePath}\n\n" +
                            "${reasons.ifBlank { "未知写入错误" }}\n\n" +
                            "推荐在芝杜「设置 → 网络」开启 Samba 服务后，直接点「重新尝试」，电脑端会自动通过 SMB 写回原视频盘。"
                    )
                    .setPositiveButton("重新尝试") { _, _ ->
                        videoFile.parentFile?.let { dir ->
                            launchSafAuthorization(
                                targetDir = dir,
                                action = PendingSafAction.MoveFallback(dir, videoFile, fallbackSrt, reopenCompletion)
                            )
                        }
                    }
                    .setNegativeButton("暂保留在备用目录", null)
                    .show()
            }
        }
    }

    private fun moveAllFallbacksAndReport(records: List<GeneratedSubtitleRecord>) {
        lifecycleScope.launch {
            var moved = 0
            var failed = 0
            var firstFailedRecord: GeneratedSubtitleRecord? = null
            var lastSmbError: String? = null
            val node = activeNode ?: SubtitleQueueManager.activeNode
            val tvIp = getDeviceLanIp().takeUnless { it.startsWith("<") }

            for (rec in records) {
                val srtFile = File(rec.srtPath)
                val videoFile = File(rec.sourcePath)
                if (!srtFile.exists() || !videoFile.exists()) continue
                var res = withContext(Dispatchers.IO) {
                    SafStorageHelper.moveFallbackToVideoDir(this@MainActivity, srtFile, videoFile)
                }
                if (!res.inSameDir && node != null) {
                    val srtText = withContext(Dispatchers.IO) {
                        runCatching { srtFile.readText(Charsets.UTF_8) }.getOrNull()
                    }
                    if (!srtText.isNullOrBlank()) {
                        val smbRes = client.requestSmbWriteback(
                            node = node,
                            sourcePath = videoFile.absolutePath,
                            srtText = srtText,
                            tvIp = tvIp
                        )
                        smbRes.onSuccess {
                            val localSidecar = File(videoFile.parentFile, sidecarZhSrtName(videoFile.name))
                            if (!StorageScanner.isSamePath(srtFile, localSidecar)) {
                                runCatching { srtFile.delete() }
                            }
                            res = com.livesub.tv.media.SaveSubtitleResult(
                                file = localSidecar,
                                inSameDir = true,
                                method = WriteMethod.PC_SMB
                            )
                        }.onFailure { err ->
                            lastSmbError = err.message
                        }
                    }
                }
                if (res.inSameDir) {
                    SubtitleIndexStore.updateAfterMove(
                        context = this@MainActivity,
                        sourcePath = videoFile.absolutePath,
                        newSrtPath = res.file.absolutePath,
                        inSameDir = true,
                        safUri = res.safUri
                    )
                    SubtitleQueueManager.markMovedToSameDir(videoFile.absolutePath, res.file, res.method)
                    moved++
                } else {
                    failed++
                    if (firstFailedRecord == null) firstFailedRecord = rec
                }
            }

            currentDir?.let { refreshCurrentDirInPlace(it) }
            val extraErr = if (failed > 0 && !lastSmbError.isNullOrBlank()) "\n\nSMB 诊断：$lastSmbError" else ""
            val builder = AlertDialog.Builder(this@MainActivity)
                .setTitle("批量移入原视频盘结果")
                .setMessage("成功移入：$moved 条\n仍需授权或失败：$failed 条$extraErr")
                .setNegativeButton("关闭", null)
            val failRec = firstFailedRecord
            if (failRec != null) {
                val targetDir = File(failRec.sourcePath).parentFile
                if (targetDir != null) {
                    builder.setPositiveButton("再次尝试 / 授权") { _, _ ->
                        val remaining = SubtitleIndexStore.listAll(this@MainActivity).filter { !it.inSameDir }
                        launchSafAuthorization(
                            targetDir = targetDir,
                            action = PendingSafAction.MoveAllFallbacks(targetDir, remaining)
                        )
                    }
                }
            }
            builder.show()
        }
    }

    private fun tryStartActivity(intent: Intent): Boolean {
        return runCatching {
            val resolved = intent.resolveActivity(packageManager)
            if (resolved != null) {
                startActivity(intent)
                true
            } else {
                false
            }
        }.getOrDefault(false)
    }

    private fun hasLegacyReadWritePermission(): Boolean {
        return ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.READ_EXTERNAL_STORAGE
        ) == PackageManager.PERMISSION_GRANTED &&
            ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.WRITE_EXTERNAL_STORAGE
            ) == PackageManager.PERMISSION_GRANTED
    }

    private fun hasAllFilesSettingsActivity(): Boolean {
        val intent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION).apply {
            data = Uri.parse("package:$packageName")
        }
        return runCatching { intent.resolveActivity(packageManager) != null }.getOrDefault(false)
    }

    private fun hasBasicReadPermission(): Boolean {
        val legacyRead = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.READ_EXTERNAL_STORAGE
        ) == PackageManager.PERMISSION_GRANTED
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            legacyRead || ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.READ_MEDIA_VIDEO
            ) == PackageManager.PERMISSION_GRANTED
        } else {
            legacyRead
        }
    }

    private fun hasFullStorageAccess(): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && Environment.isExternalStorageManager()) {
            return true
        }
        return hasLegacyReadWritePermission()
    }

    private fun requestStoragePermission() {
        if (!hasLegacyReadWritePermission()) {
            ActivityCompat.requestPermissions(
                this,
                arrayOf(
                    Manifest.permission.READ_EXTERNAL_STORAGE,
                    Manifest.permission.WRITE_EXTERNAL_STORAGE
                ),
                1001
            )
            return
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !Environment.isExternalStorageManager()) {
            val appAllFilesIntent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION).apply {
                data = Uri.parse("package:$packageName")
            }
            if (tryStartActivity(appAllFilesIntent)) return
            if (tryStartActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))) return

            val detailsIntent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                data = Uri.parse("package:$packageName")
            }
            if (tryStartActivity(detailsIntent)) {
                Toast.makeText(
                    this,
                    "请在「权限 → 文件和媒体」中选择“始终允许”",
                    Toast.LENGTH_LONG
                ).show()
                return
            }

            AlertDialog.Builder(this)
                .setTitle("请手动授予存储权限")
                .setMessage(
                    "当前电视系统没有提供内置的“所有文件访问”设置页。\n\n" +
                        "请前往电视「系统设置 → 应用 → LiveSub TV → 权限」，开启文件和媒体访问权限。\n\n" +
                        "如果无法直接写入外置盘，可在字幕生成完成页一键授权 SAF 写入。"
                )
                .setPositiveButton("知道了", null)
                .show()
        }
    }

    private fun showReadDeniedDialog(file: File) {
        val builder = AlertDialog.Builder(this)
            .setTitle("没有权限读取此文件")
        if (!hasLegacyReadWritePermission()) {
            builder
                .setMessage(
                    "文件：${file.name}\n\n" +
                        "系统拒绝读取（EACCES），尚未授予存储读写权限。\n" +
                        "请点击下方按钮在系统弹窗中选择「允许」。"
                )
                .setPositiveButton("立即授予存储权限") { _, _ -> requestStoragePermission() }
                .setNegativeButton("取消", null)
        } else {
            builder
                .setMessage(
                    "文件：${file.name}\n\n" +
                        "当前外置盘或电视系统拦截了直接读取（EACCES）。\n" +
                        "请前往电视「系统设置 → 应用 → LiveSub TV → 权限 → 文件和媒体」，开启“始终允许”。"
                )
                .setPositiveButton("打开应用权限页") { _, _ ->
                    val details = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                        data = Uri.parse("package:$packageName")
                    }
                    if (!tryStartActivity(details)) {
                        requestStoragePermission()
                    }
                }
                .setNegativeButton("知道了", null)
        }
        builder.show()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == 1001) {
            refreshStorageState()
            val anyGranted = grantResults.any { it == PackageManager.PERMISSION_GRANTED }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !hasFullStorageAccess() && !anyGranted) {
                Toast.makeText(
                    this,
                    "部分 TV 盒子需在系统应用权限中开启“始终允许”",
                    Toast.LENGTH_LONG
                ).show()
            }
        }
    }

    // ----- Directory browsing & navigation -----

    private fun refreshStorageState() {
        val fullGranted = hasFullStorageAccess()
        val basicGranted = hasBasicReadPermission()
        val wantVis = if (fullGranted) View.GONE else View.VISIBLE
        if (btnPermission.visibility != wantVis) btnPermission.visibility = wantVis
        if (!fullGranted) {
            val (wantText, wantColor) = if (basicGranted && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                "外置盘权限" to R.color.accent_amber
            } else {
                "存储权限" to R.color.text_primary
            }
            if (btnPermission.text.toString() != wantText) {
                btnPermission.text = wantText
                btnPermission.setTextColor(ContextCompat.getColor(this, wantColor))
            }
        }

        val roots = StorageScanner.discoverStorageRoots(this)
        cachedRoots = roots
        val cur = currentDir
        if (cur == null) {
            if (!hasAutoEnteredSingleRoot && roots.size == 1) {
                hasAutoEnteredSingleRoot = true
                openDirectory(roots.first(), pushPrevious = false)
            } else {
                showStorageRoots(rescan = false)
            }
        } else {
            refreshCurrentDirInPlace(cur)
        }
    }

    private fun showStorageRoots(rescan: Boolean) {
        if (rescan) {
            cachedRoots = StorageScanner.discoverStorageRoots(this)
        }
        navHistory.clear()
        currentDir = null
        btnUp.visibility = View.GONE
        btnRoots.visibility = View.VISIBLE
        adapter.highlightedPath = null

        val roots = cachedRoots
        items.clear()
        if (roots.isEmpty()) {
            tvPath.text = "未发现可读存储"
            adapter.notifyDataSetChanged()
            tvEmpty.text = "未发现可读存储，请点击上方「存储权限」授予访问权限"
            tvEmpty.visibility = View.VISIBLE
        } else {
            tvPath.text = "存储设备 (${roots.size})"
            roots.forEach { f ->
                items.add(MediaItem(f, true, f.absolutePath, "磁盘"))
            }
            adapter.notifyDataSetChanged()
            rvFiles.scrollToPosition(0)
            tvEmpty.visibility = View.GONE
        }
    }

    private fun refreshCurrentDirInPlace(dir: File, preserveFocus: Boolean = true) {
        val hadListFocus = preserveFocus && rvFiles.hasFocus()
        val focusedPos = if (hadListFocus) {
            rvFiles.focusedChild?.let { rvFiles.getChildAdapterPosition(it) } ?: RecyclerView.NO_POSITION
        } else {
            RecyclerView.NO_POSITION
        }
        val focusedKey = if (focusedPos in items.indices) {
            itemStableKey(items[focusedPos])
        } else {
            null
        }

        val list = StorageScanner.listDirectory(dir) { file ->
            SubtitleIndexStore.findExistingSubtitle(this, file)
        }
        val atRootWithNoHistory = navHistory.isEmpty() && cachedRoots.any { StorageScanner.isSamePath(it, dir) }
        val upLabel = if (atRootWithNoHistory) ".. 返回磁盘列表" else ".. 返回上一级"
        val upBadge = if (atRootWithNoHistory) "磁盘列表" else "返回上级"

        val newItems = ArrayList<MediaItem>(list.size + 1)
        newItems.add(
            MediaItem(
                file = dir,
                isDirectory = true,
                displayName = upLabel,
                badge = upBadge,
                isParentNav = true
            )
        )
        newItems.addAll(list)

        val sameStructure = newItems.size == items.size && newItems.indices.all { i ->
            itemStableKey(newItems[i]) == itemStableKey(items[i])
        }

        if (sameStructure) {
            for (i in newItems.indices) {
                val oldItem = items[i]
                val newItem = newItems[i]
                if (oldItem.displayName != newItem.displayName ||
                    oldItem.badge != newItem.badge ||
                    oldItem.subtitleState != newItem.subtitleState ||
                    oldItem.existingSrtPath != newItem.existingSrtPath
                ) {
                    items[i] = newItem
                    adapter.notifyItemChanged(i)
                }
            }
        } else {
            items.clear()
            items.addAll(newItems)
            adapter.notifyDataSetChanged()
            if (hadListFocus && items.isNotEmpty()) {
                val restoreIdx = if (focusedKey != null) {
                    items.indexOfFirst { itemStableKey(it) == focusedKey }
                        .takeIf { it >= 0 }
                        ?: focusedPos.coerceIn(0, items.lastIndex)
                } else {
                    focusedPos.coerceIn(0, items.lastIndex)
                }
                rvFiles.post {
                    rvFiles.findViewHolderForAdapterPosition(restoreIdx)?.itemView?.requestFocus()
                }
            }
        }

        if (list.isEmpty()) {
            tvEmpty.text = "当前目录没有视频或 .srt 字幕文件（可点上方「返回上一级」）"
            tvEmpty.visibility = View.VISIBLE
        } else {
            tvEmpty.visibility = View.GONE
        }
    }

    private fun openDirectory(
        dir: File,
        pushPrevious: Boolean = false,
        highlightFile: File? = null
    ) {
        val prev = currentDir
        if (pushPrevious && prev != null && !StorageScanner.isSamePath(prev, dir)) {
            navHistory.addLast(prev)
        }
        currentDir = dir
        tvPath.text = dir.absolutePath
        btnUp.visibility = View.VISIBLE
        btnRoots.visibility = View.VISIBLE
        adapter.highlightedPath = highlightFile?.let { SafStorageHelper.normalizePath(it.absolutePath) }

        refreshCurrentDirInPlace(dir, preserveFocus = false)

        if (highlightFile != null) {
            val targetNorm = SafStorageHelper.normalizePath(highlightFile.absolutePath)
            val targetIdx = items.indexOfFirst {
                !it.isParentNav && SafStorageHelper.normalizePath(it.file.absolutePath) == targetNorm
            }
            if (targetIdx >= 0) {
                rvFiles.scrollToPosition(targetIdx)
                rvFiles.post {
                    rvFiles.findViewHolderForAdapterPosition(targetIdx)?.itemView?.requestFocus()
                }
                return
            }
        }
        rvFiles.scrollToPosition(0)
    }

    private fun navigateToFile(targetFile: File) {
        val dir = targetFile.parentFile
        if (dir == null || !dir.exists()) {
            Toast.makeText(this, "目标目录不存在或无法访问：${targetFile.absolutePath}", Toast.LENGTH_LONG).show()
            return
        }
        openDirectory(dir, pushPrevious = true, highlightFile = targetFile)
        Toast.makeText(this, "已定位到：${targetFile.name}", Toast.LENGTH_SHORT).show()
    }

    private fun navigateUp(): Boolean {
        val cur = currentDir ?: return false
        if (navHistory.isNotEmpty()) {
            val prev = navHistory.removeLast()
            openDirectory(prev, pushPrevious = false)
            return true
        }
        if (cachedRoots.any { StorageScanner.isSamePath(it, cur) }) {
            showStorageRoots(rescan = false)
            return true
        }
        val parent = cur.parentFile
        if (parent != null &&
            runCatching { parent.canRead() }.getOrDefault(false) &&
            parent.absolutePath != "/storage" &&
            parent.absolutePath != "/storage/emulated"
        ) {
            openDirectory(parent, pushPrevious = false)
            return true
        }
        showStorageRoots(rescan = false)
        return true
    }

    // ----- Item selection & duplicate interception -----

    private fun onItemSelected(item: MediaItem) {
        if (item.isParentNav) {
            navigateUp()
            return
        }
        if (item.isDirectory) {
            openDirectory(item.file, pushPrevious = true)
            return
        }

        // Prevent accidentally re-translating an already generated `.zh.srt`
        if (item.isSubtitle && SubtitleIndexStore.isAlreadyTranslatedSrt(item.file)) {
            showAlreadyBilingualSrtDialog(item.file)
            return
        }

        // IMPORTANT: Check for existing external subtitles BEFORE checking PC node connection!
        val existing = SubtitleIndexStore.findExistingSubtitle(this, item.file)
        if (existing != null) {
            showAlreadyTranslatedDialog(item, existing)
            return
        }

        // Strict 3-step funnel for videos:
        // Step 1: Probe embedded subtitles locally (zero PC / zero ASR cost).
        if (!item.isSubtitle) {
            startStep1ProbeEmbeddedSubtitles(item)
            return
        }

        val node = activeNode
        if (node == null) {
            Toast.makeText(this, "尚未发现局域网算力节点，请确认电脑已启动 LiveSubNode.exe", Toast.LENGTH_LONG).show()
            return
        }
        enqueueSingleWithChecks(node, item.file, item.displayName, isSubtitle = true, forceRegenerate = false)
    }

    // ----- Strict 3-step decoupled funnel: 1. Probe -> 2. Online Download -> 3. AI Transcribe -----

    private fun startStep1ProbeEmbeddedSubtitles(item: MediaItem) {
        Toast.makeText(this, "① 正在探测视频内嵌字幕...", Toast.LENGTH_SHORT).show()
        lifecycleScope.launch {
            val probe = withContext(Dispatchers.IO) {
                EmbeddedSubtitleProber.probe(item.file)
            }
            val err = probe.error
            if (err != null && (err.contains("EACCES", ignoreCase = true) || err.contains("Permission denied", ignoreCase = true))) {
                Toast.makeText(this@MainActivity, "无权限读取文件 ($err)，请先授予存储访问权限", Toast.LENGTH_LONG).show()
                item.file.parentFile?.let { showAlternativeWritePermissionDialog(it, action = null) }
                return@launch
            }

            // Step 1 HIT: video already contains Chinese subtitle -> STOP before download or ASR!
            if (probe.hasChineseSubtitle) {
                showEmbeddedChineseDetectedDialog(item, probe)
                return@launch
            }

            // Step 1 confirmed NO embedded Chinese subtitle -> proceed to Step 2 (online search)
            val node = activeNode
            if (node == null) {
                Toast.makeText(
                    this@MainActivity,
                    "① 未检测到内嵌中文字幕；尚未发现局域网电脑节点，请先启动 LiveSubNode.exe",
                    Toast.LENGTH_LONG
                ).show()
                return@launch
            }
            startStep2OnlineSubtitleSearch(node, item, probe)
        }
    }

    private fun showEmbeddedChineseDetectedDialog(item: MediaItem, probe: EmbeddedSubtitleProbeResult) {
        val node = activeNode
        val header = buildString {
            append("文件：${item.displayName}\n")
            append("大小：${formatSize(item.file.length())}\n")
            append("探测结果：${probe.chineseSummary()}（共 ${probe.tracks.size} 条内嵌字幕轨）\n\n")
            append("该视频已自带内嵌中文字幕，已自动拦截下载与 AI 听写，避免重复劳动。")
        }
        createVerticalButtonDialog(
            title = "✅ 已检测到视频内嵌中文字幕",
            headerText = header
        ) { box, dismiss ->
            val bPlay = addDialogButton(
                box,
                "▶ 直接播放视频（使用自带内嵌中字）",
                R.color.accent_green,
                bold = true
            ) {
                dismiss()
                launchExternalPlayer(item.file)
            }
            if (probe.hasTextChineseSubtitle && node != null) {
                addDialogButton(
                    box,
                    "📤 仅提取内嵌中字为外挂 .zh.srt（零听写）",
                    R.color.accent_blue,
                    bold = false
                ) {
                    dismiss()
                    extractEmbeddedChineseWithChecks(node, item)
                }
            }
            if (node != null) {
                addDialogButton(box, "🌐 仍要搜索网上其他中文字幕") {
                    dismiss()
                    startStep2OnlineSubtitleSearch(node, item, probe)
                }
                addDialogButton(box, "🎙️ 仍要强制 AI 语音听写", R.color.accent_amber) {
                    dismiss()
                    enqueueSingleWithChecks(node, item.file, item.displayName, isSubtitle = false, forceRegenerate = true)
                }
            }
            addDialogButton(box, "关闭") { dismiss() }
            bPlay
        }
    }

    private fun extractEmbeddedChineseWithChecks(node: DiscoveredNode, item: MediaItem) {
        if (!isDirectModeEnabled() && item.file.length() > AudioTrackExtractor.FALLBACK_MAX_BYTES) {
            AlertDialog.Builder(this)
                .setTitle("提取内嵌中字需要开启局域网直读")
                .setMessage(
                    "文件：${item.displayName}（${formatSize(item.file.length())}）\n\n" +
                        "超过 180 MB，需要临时开启内置局域网直读通道，由电脑仅读取并提取内嵌中文字幕（零 AI 听写）。\n\n" +
                        "出于安全与透明考虑，绝不会后台静默开启。"
                )
                .setPositiveButton("本次开启直读并提取") { _, _ ->
                    performExtractEmbeddedChinese(node, item)
                }
                .setNeutralButton("始终开启并提取") { _, _ ->
                    prefs.edit().putBoolean(KEY_DIRECT_MODE, true).apply()
                    refreshDirectModeButton()
                    performExtractEmbeddedChinese(node, item)
                }
                .setNegativeButton("取消", null)
                .show()
            return
        }
        performExtractEmbeddedChinese(node, item)
    }

    private fun performExtractEmbeddedChinese(node: DiscoveredNode, item: MediaItem) {
        Toast.makeText(this, "正在由电脑提取内嵌中文字幕（零听写）...", Toast.LENGTH_SHORT).show()
        lifecycleScope.launch {
            val startMs = System.currentTimeMillis()
            var server: LanStreamServer? = null
            var token: String? = null
            try {
                server = LanStreamServer(0)
                val (tok, encodedName) = server.registerFile(item.file)
                token = tok
                val localIp = withContext(Dispatchers.IO) {
                    LanStreamServer.resolveLocalIpForTarget(node.host, node.beacon.httpPort)
                } ?: error("无法获取本机局域网 IP")
                val streamUrl = server.buildStreamUrl(localIp, tok, encodedName)

                val inspectRes = client.inspectEmbeddedSubtitles(node, streamUrl).getOrThrow()
                val zhIdx = inspectRes.bestZhIndex
                    ?: inspectRes.tracks.firstOrNull { it.isZh && !it.isForced }?.index
                    ?: error("电脑 ffprobe 未定位到可提取的文本中文字幕轨（可能为图形字幕）")

                val extractRes = client.extractEmbeddedSubtitle(
                    node = node,
                    streamUrl = streamUrl,
                    streamIndex = zhIdx,
                    sourcePath = item.file.absolutePath,
                    tvIp = localIp
                ).getOrThrow()

                val savedFile: File
                val inSameDir: Boolean
                val method: WriteMethod
                val posixErr: String?
                val safErr: String?
                val safUriStr: String?

                if (!extractRes.writtenPath.isNullOrBlank()) {
                    savedFile = File(item.file.parentFile, sidecarZhSrtName(item.file.name))
                    inSameDir = true
                    method = WriteMethod.PC_SMB
                    posixErr = null
                    safErr = null
                    safUriStr = null
                } else {
                    val text = extractRes.srtText
                    if (text.isNullOrBlank()) error("提取结果为空")
                    val saveRes = withContext(Dispatchers.IO) {
                        SafStorageHelper.saveSubtitleSmart(this@MainActivity, item.file, text.toByteArray(Charsets.UTF_8))
                    }
                    savedFile = saveRes.file
                    inSameDir = saveRes.inSameDir
                    method = saveRes.method
                    posixErr = saveRes.posixError
                    safErr = saveRes.safError
                    safUriStr = saveRes.safUri
                }

                SubtitleIndexStore.recordGenerated(
                    this@MainActivity,
                    GeneratedSubtitleRecord(
                        sourcePath = item.file.absolutePath,
                        sourceName = item.displayName,
                        sourceSize = runCatching { item.file.length() }.getOrDefault(0L),
                        sourceLastModified = runCatching { item.file.lastModified() }.getOrDefault(0L),
                        srtPath = savedFile.absolutePath,
                        inSameDir = inSameDir,
                        subtitleCount = extractRes.subtitleCount,
                        createdAtMs = System.currentTimeMillis(),
                        safUri = safUriStr
                    )
                )

                currentDir?.let { refreshCurrentDirInPlace(it) }
                lastVideoFile = item.file
                lastSrtFile = savedFile
                btnPlay.visibility = View.VISIBLE
                btnLocateSrt.visibility = View.VISIBLE

                val donePreview = BatchQueueItem(
                    id = "extract-${System.currentTimeMillis()}",
                    file = item.file,
                    displayName = item.displayName,
                    isSubtitle = false,
                    allowDirectStream = isDirectModeEnabled(),
                    status = QueueItemStatus.DONE,
                    progress = 100,
                    detail = if (inSameDir) "内嵌中字已提取落盘（零听写）" else "内嵌中字已提取并暂存（零听写）",
                    subtitleCount = extractRes.subtitleCount,
                    elapsedMs = System.currentTimeMillis() - startMs,
                    savedSrtPath = savedFile.absolutePath,
                    inSameDir = inSameDir,
                    writeMethod = method,
                    posixError = posixErr,
                    safError = safErr
                )
                lastCompletedItem = donePreview
                showJobCompletionDialog(donePreview)
            } catch (e: Exception) {
                Toast.makeText(this@MainActivity, "提取内嵌中字失败：${e.message}", Toast.LENGTH_LONG).show()
            } finally {
                token?.let { tok -> server?.unregisterToken(tok) }
                server?.stop()
            }
        }
    }

    private fun startStep2OnlineSubtitleSearch(
        node: DiscoveredNode,
        item: MediaItem,
        probe: EmbeddedSubtitleProbeResult
    ) {
        Toast.makeText(this, "① 确认无内嵌中字 → ② 正在搜索网上现成中字...", Toast.LENGTH_SHORT).show()
        lifecycleScope.launch {
            val res = client.searchOnlineSubtitles(node, item.displayName)
            res.onSuccess { list ->
                if (list.isEmpty()) {
                    showStep3AiTranscriptionDialog(node, item, probe, "暂未搜到匹配的现成中文字幕")
                } else {
                    showOnlineSubtitleResultsDialog(node, item, list, probe)
                }
            }.onFailure { err ->
                showStep3AiTranscriptionDialog(node, item, probe, err.message ?: "在线搜索失败")
            }
        }
    }

    private fun showOnlineSubtitleResultsDialog(
        node: DiscoveredNode,
        item: MediaItem,
        results: List<com.livesub.tv.protocol.OnlineSubtitleItem>,
        probe: EmbeddedSubtitleProbeResult
    ) {
        val foreignNote = if (probe.hasForeignTextSubtitle) {
            "（含外语内嵌轨：${probe.foreignSummary()}）"
        } else {
            ""
        }
        val top = results.take(10)
        createVerticalButtonDialog(
            title = "🌐 第 2 步：选择网上现成中字（${top.size} 条）",
            headerText = "① 内嵌探测：未发现内嵌中字$foreignNote\n② 网上搜索：找到匹配中字，点击即下，无需听写。"
        ) { box, dismiss ->
            var first: View? = null
            top.forEachIndexed { idx, sub ->
                val tag = "[${sub.languageLabel}·${sub.ext.uppercase(Locale.ROOT)}]"
                val label = "$tag ${sub.title}"
                val color = if (sub.isBilingual) R.color.accent_green else if (sub.isZh) R.color.accent_blue else R.color.text_primary
                val btn = addDialogButton(box, label, color, bold = idx == 0) {
                    dismiss()
                    downloadAndApplyOnlineSubtitle(node, item, sub)
                }
                if (first == null) first = btn
            }
            val fallbackLabel = if (probe.hasForeignTextSubtitle) {
                "🔤 都不满意 → 第 3 步：翻译内嵌外语字幕（免听写）"
            } else {
                "🎙️ 都不满意 → 第 3 步：AI 语音听写 + 翻译"
            }
            addDialogButton(box, fallbackLabel, R.color.accent_amber) {
                dismiss()
                showStep3AiTranscriptionDialog(node, item, probe, "已跳过网上搜索结果")
            }
            addDialogButton(box, "取消") { dismiss() }
            first
        }
    }

    private fun showStep3AiTranscriptionDialog(
        node: DiscoveredNode,
        item: MediaItem,
        probe: EmbeddedSubtitleProbeResult,
        step2Reason: String
    ) {
        val following = if (item.file.parentFile != null) {
            StorageScanner.listUntranslatedFollowingVideos(item.file.parentFile!!, item.file) { f ->
                SubtitleIndexStore.findExistingSubtitle(this, f)
            }
        } else {
            emptyList()
        }
        val step1Line = if (probe.hasForeignTextSubtitle) {
            "① 内嵌探测：无中字（检测到外语轨：${probe.foreignSummary()}，可直接翻译免听写）"
        } else {
            "① 内嵌探测：未发现内嵌字幕"
        }
        val header = buildString {
            append("文件：${item.displayName}\n")
            append("大小：${formatSize(item.file.length())}\n\n")
            append("$step1Line\n")
            append("② 网上搜索：$step2Reason\n\n")
            append("现在可以安全进入第 3 步，避免重复劳动。")
        }
        val primaryLabel = if (probe.hasForeignTextSubtitle) {
            "🔤 第 3 步：翻译内嵌外语字幕（免语音听写）"
        } else {
            "🎙️ 第 3 步：开始 AI 语音听写 + 翻译"
        }
        createVerticalButtonDialog(
            title = "第 3 步：进入 AI 生成字幕",
            headerText = header
        ) { box, dismiss ->
            val bAi = addDialogButton(box, primaryLabel, R.color.accent_green, bold = true) {
                dismiss()
                enqueueSingleWithChecks(node, item.file, item.displayName, isSubtitle = false, forceRegenerate = false)
            }
            if (following.isNotEmpty()) {
                addDialogButton(
                    box,
                    "📦 本集 + 后台排队后续 ${following.size} 集（逐集先探测跳过已有中字）",
                    R.color.accent_amber
                ) {
                    dismiss()
                    enqueueBatchWithPreChecks(listOf(item.file) + following, playAfterVideo = null)
                }
            }
            addDialogButton(box, "🔄 重新搜索网上中字", R.color.accent_blue) {
                dismiss()
                startStep2OnlineSubtitleSearch(node, item, probe)
            }
            addDialogButton(box, "关闭") { dismiss() }
            bAi
        }
    }

    private fun downloadAndApplyOnlineSubtitle(
        node: DiscoveredNode,
        item: MediaItem,
        sub: com.livesub.tv.protocol.OnlineSubtitleItem
    ) {
        Toast.makeText(this, "正在下载并标准化字幕...", Toast.LENGTH_SHORT).show()
        lifecycleScope.launch {
            val tvIp = getDeviceLanIp()
            val res = client.downloadOnlineSubtitle(node, sub, item.file.absolutePath, tvIp)
            res.onSuccess { dl ->
                val savedFile: File
                val inSameDir: Boolean
                val method: WriteMethod
                val posixErr: String?
                val safErr: String?
                val safUriStr: String?

                if (dl.smbWritten && !dl.writtenPath.isNullOrBlank()) {
                    savedFile = File(item.file.parentFile, com.livesub.tv.protocol.sidecarZhSrtName(item.file.name))
                    inSameDir = true
                    method = WriteMethod.PC_SMB
                    posixErr = null
                    safErr = null
                    safUriStr = null
                } else {
                    val text = dl.srtText
                    if (text.isNullOrBlank()) {
                        Toast.makeText(this@MainActivity, "未收到字幕内容", Toast.LENGTH_LONG).show()
                        return@onSuccess
                    }
                    val saveRes = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                        SafStorageHelper.saveSubtitleSmart(this@MainActivity, item.file, text.toByteArray(Charsets.UTF_8))
                    }
                    savedFile = saveRes.file
                    inSameDir = saveRes.inSameDir
                    method = saveRes.method
                    posixErr = saveRes.posixError
                    safErr = saveRes.safError
                    safUriStr = saveRes.safUri
                }

                SubtitleIndexStore.recordGenerated(
                    this@MainActivity,
                    GeneratedSubtitleRecord(
                        sourcePath = item.file.absolutePath,
                        sourceName = item.displayName,
                        sourceSize = runCatching { item.file.length() }.getOrDefault(0L),
                        sourceLastModified = runCatching { item.file.lastModified() }.getOrDefault(0L),
                        srtPath = savedFile.absolutePath,
                        inSameDir = inSameDir,
                        subtitleCount = dl.subtitleCount,
                        createdAtMs = System.currentTimeMillis(),
                        safUri = safUriStr
                    )
                )

                currentDir?.let { refreshCurrentDirInPlace(it) }
                lastVideoFile = item.file
                lastSrtFile = savedFile
                btnPlay.visibility = View.VISIBLE
                btnLocateSrt.visibility = View.VISIBLE

                val donePreview = BatchQueueItem(
                    id = "online-${System.currentTimeMillis()}",
                    file = item.file,
                    displayName = item.displayName,
                    isSubtitle = false,
                    allowDirectStream = isDirectModeEnabled(),
                    status = QueueItemStatus.DONE,
                    progress = 100,
                    detail = if (inSameDir) "在线中字已落盘" else "在线中字已暂存",
                    subtitleCount = dl.subtitleCount,
                    elapsedMs = 0L,
                    savedSrtPath = savedFile.absolutePath,
                    inSameDir = inSameDir,
                    writeMethod = method,
                    posixError = posixErr,
                    safError = safErr
                )
                lastCompletedItem = donePreview
                showJobCompletionDialog(donePreview)
            }.onFailure { err ->
                Toast.makeText(this@MainActivity, "下载失败：${err.message}", Toast.LENGTH_LONG).show()
            }
        }
    }

    private fun enqueueSingleWithChecks(
        node: DiscoveredNode,
        file: File,
        displayName: String,
        isSubtitle: Boolean,
        forceRegenerate: Boolean
    ) {
        // Non-silent large-file check upfront when direct mode is off
        if (!isSubtitle && !isDirectModeEnabled() && file.length() > AudioTrackExtractor.FALLBACK_MAX_BYTES) {
            showLargeFileDirectPrompt(
                node = node,
                file = file,
                displayName = displayName,
                isSubtitle = false,
                forceRegenerate = forceRegenerate,
                reason = "视频文件较大（可能需要按需直读音轨或内嵌字幕）",
                fileSizeBytes = file.length()
            )
            return
        }

        val added = SubtitleQueueManager.enqueue(
            this,
            node,
            listOf(
                BatchQueueRequest(
                    file = file,
                    displayName = displayName,
                    isSubtitle = isSubtitle,
                    allowDirectStream = isDirectModeEnabled(),
                    forceRegenerate = forceRegenerate
                )
            )
        )
        if (added > 0) {
            Toast.makeText(this, "已加入队列：$displayName", Toast.LENGTH_SHORT).show()
        } else {
            Toast.makeText(this, "该文件已在后台队列中", Toast.LENGTH_SHORT).show()
        }
    }

    // ----- Dialog builders (TV D-Pad friendly vertical button lists) -----

    private fun createVerticalButtonDialog(
        title: String,
        headerText: String,
        previewText: String? = null,
        configureButtons: (container: LinearLayout, dismiss: () -> Unit) -> View?
    ): AlertDialog {
        val outer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(22), dp(14), dp(22), dp(16))
        }

        val tvHeader = TextView(this).apply {
            text = headerText
            setTextColor(ContextCompat.getColor(this@MainActivity, R.color.text_primary))
            textSize = 14f
            setLineSpacing(dp(2).toFloat(), 1.15f)
        }
        outer.addView(tvHeader)

        if (!previewText.isNullOrBlank()) {
            val tvPreview = TextView(this).apply {
                text = previewText
                setBackgroundColor(ContextCompat.getColor(this@MainActivity, R.color.card_dark))
                setTextColor(ContextCompat.getColor(this@MainActivity, R.color.text_secondary))
                textSize = 13f
                setPadding(dp(12), dp(10), dp(12), dp(10))
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply {
                    topMargin = dp(10)
                }
            }
            outer.addView(tvPreview)
        }

        val btnBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(12)
            }
        }
        outer.addView(btnBox)

        val scroll = ScrollView(this).apply {
            addView(outer)
        }

        val dialog = AlertDialog.Builder(this)
            .setTitle(title)
            .setView(scroll)
            .create()

        val defaultFocus = configureButtons(btnBox) { dialog.dismiss() }
        dialog.setOnShowListener {
            defaultFocus?.requestFocus()
        }
        dialog.show()
        return dialog
    }

    private fun addDialogButton(
        container: LinearLayout,
        label: String,
        colorRes: Int = R.color.text_primary,
        bold: Boolean = false,
        onClick: () -> Unit
    ): Button {
        val btn = Button(this).apply {
            text = label
            isAllCaps = false
            isFocusable = true
            isFocusableInTouchMode = false
            setBackgroundResource(R.drawable.btn_tv_selector)
            setTextColor(ContextCompat.getColor(this@MainActivity, colorRes))
            textSize = 15f
            if (bold) setTypeface(null, Typeface.BOLD)
            setPadding(dp(16), dp(10), dp(16), dp(10))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                bottomMargin = dp(8)
            }
            setOnClickListener { onClick() }
        }
        container.addView(btn)
        return btn
    }

    // ----- 1. Completion navigation dialog -----

    private fun showJobCompletionDialog(done: BatchQueueItem) {
        val srtFile = done.savedSrtPath?.let { File(it) }
        val preview = srtFile?.let { SubtitleIndexStore.readPreviewLines(it, maxCues = 3) }
        val sec = String.format(Locale.US, "%.1f", done.elapsedMs / 1000.0)
        val statusLine = if (done.inSameDir) {
            val tag = when (done.writeMethod) {
                WriteMethod.PC_SMB -> "（已由电脑通过 SMB 直接写入）"
                WriteMethod.SAF -> "（通过 SAF 直接写入原盘）"
                else -> "（直接写入同目录）"
            }
            "✅ 已直接保存到原视频同目录 $tag"
        } else {
            val why = done.posixError ?: "外置盘尚未授权写入"
            "⚠️ 原盘无法直接写入，已暂存到备用目录\n原因：$why"
        }
        val header = buildString {
            append("文件：${done.displayName}\n")
            append("字幕：${done.subtitleCount} 条 · 耗时 ${sec}s\n")
            append("$statusLine\n")
            append("路径：${done.savedSrtPath ?: "未知"}")
        }

        val following = if (!done.isSubtitle && done.file.parentFile != null) {
            StorageScanner.listUntranslatedFollowingVideos(done.file.parentFile!!, done.file) { f ->
                SubtitleIndexStore.findExistingSubtitle(this, f)
            }
        } else {
            emptyList()
        }

        createVerticalButtonDialog(
            title = "🎉 双语字幕生成完成",
            headerText = header,
            previewText = preview?.let { "前 3 条字幕预览：\n$it" }
        ) { box, dismiss ->
            var defaultFocus: View? = null
            if (!done.inSameDir && srtFile != null && !done.isSubtitle) {
                val bMove = addDialogButton(
                    box,
                    "🔓 授权写入原视频盘并移入",
                    R.color.accent_amber,
                    bold = true
                ) {
                    dismiss()
                    val dir = done.file.parentFile ?: return@addDialogButton
                    launchSafAuthorization(
                        targetDir = dir,
                        action = PendingSafAction.MoveFallback(dir, done.file, srtFile, reopenCompletion = true)
                    )
                }
                defaultFocus = bMove
            }

            if (srtFile != null && srtFile.exists()) {
                val bLoc = addDialogButton(
                    box,
                    "📂 导航到字幕所在目录",
                    R.color.accent_blue,
                    bold = done.inSameDir
                ) {
                    dismiss()
                    navigateToFile(srtFile)
                }
                if (defaultFocus == null && done.isSubtitle) defaultFocus = bLoc
            }

            if (!done.isSubtitle && following.isNotEmpty()) {
                addDialogButton(
                    box,
                    "⚡ 播放本集 + 后台排队后续 ${following.size} 集",
                    R.color.accent_green,
                    bold = true
                ) {
                    dismiss()
                    enqueueBatchWithPreChecks(following, playAfterVideo = done.file)
                }
            }

            if (!done.isSubtitle && done.file.exists()) {
                val bPlay = addDialogButton(
                    box,
                    "▶ 立即播放视频",
                    R.color.accent_green,
                    bold = done.inSameDir && following.isEmpty()
                ) {
                    dismiss()
                    launchExternalPlayer(done.file)
                }
                if (defaultFocus == null) defaultFocus = bPlay
            }

            if (!done.inSameDir && done.file.parentFile != null) {
                addDialogButton(box, "🎬 回到原视频目录") {
                    dismiss()
                    navigateToFile(done.file)
                }
            }

            addDialogButton(box, "关闭") { dismiss() }
            defaultFocus
        }
    }

    // ----- 2. Duplicate detection interception dialog -----

    private fun showAlreadyTranslatedDialog(item: MediaItem, match: ExistingSubtitleMatch) {
        val locText = if (match.inSameDir) {
            "✅ 已在原视频同目录"
        } else {
            "⚠️ 已生成但暂存在备用目录（原盘未写入）"
        }
        val extraInfo = match.record?.let { rec ->
            val fmt = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault())
            "\n条数：${rec.subtitleCount} 条 · 时间：${fmt.format(Date(rec.createdAtMs))}"
        }.orEmpty()
        val sizeText = formatSize(match.srtFile.length())
        val header = buildString {
            append("文件：${item.displayName}\n")
            append("状态：$locText\n")
            append("字幕：${match.srtFile.name} ($sizeText)$extraInfo\n")
            append("路径：${match.srtFile.absolutePath}\n\n")
            append("已自动拦截，避免重复识别翻译浪费时间。")
        }

        val following = if (!item.isSubtitle && item.file.parentFile != null) {
            StorageScanner.listUntranslatedFollowingVideos(item.file.parentFile!!, item.file) { f ->
                SubtitleIndexStore.findExistingSubtitle(this, f)
            }
        } else {
            emptyList()
        }

        createVerticalButtonDialog(
            title = "已检测到已有双语字幕（防重复）",
            headerText = header
        ) { box, dismiss ->
            var defaultFocus: View? = null

            if (!match.inSameDir && !item.isSubtitle) {
                val bMove = addDialogButton(
                    box,
                    "🔓 授权写入原视频盘并移入",
                    R.color.accent_amber,
                    bold = true
                ) {
                    dismiss()
                    val dir = item.file.parentFile ?: return@addDialogButton
                    if (SafStorageHelper.canWriteToDir(this, dir)) {
                        moveSingleFallbackAndRefresh(item.file, match.srtFile, reopenCompletion = false)
                    } else {
                        launchSafAuthorization(
                            targetDir = dir,
                            action = PendingSafAction.MoveFallback(dir, item.file, match.srtFile, reopenCompletion = false)
                        )
                    }
                }
                defaultFocus = bMove
            }

            if (!item.isSubtitle && following.isNotEmpty()) {
                val bNext = addDialogButton(
                    box,
                    "⚡ 播放本集 + 后台排队后续 ${following.size} 集",
                    R.color.accent_green,
                    bold = true
                ) {
                    dismiss()
                    enqueueBatchWithPreChecks(following, playAfterVideo = item.file)
                }
                if (defaultFocus == null) defaultFocus = bNext
            }

            if (!item.isSubtitle) {
                val bPlay = addDialogButton(
                    box,
                    "▶ 直接播放视频",
                    R.color.accent_green
                ) {
                    dismiss()
                    launchExternalPlayer(item.file)
                }
                if (defaultFocus == null) defaultFocus = bPlay
            }

            val bNav = addDialogButton(box, "📂 导航到字幕位置", R.color.accent_blue) {
                dismiss()
                navigateToFile(match.srtFile)
            }
            if (defaultFocus == null) defaultFocus = bNav

            addDialogButton(box, "👁 预览字幕内容") {
                dismiss()
                showSubtitlePreviewDialog(match.srtFile)
            }

            addDialogButton(box, "🔄 强制重新识别翻译（覆盖现有）", R.color.accent_amber) {
                dismiss()
                val node = activeNode
                if (node == null) {
                    Toast.makeText(this, "尚未发现局域网算力节点，请确认电脑已启动 LiveSubNode.exe", Toast.LENGTH_LONG).show()
                    return@addDialogButton
                }
                enqueueSingleWithChecks(node, item.file, item.displayName, item.isSubtitle, forceRegenerate = true)
            }

            addDialogButton(box, "🗑 删除字幕文件", R.color.accent_danger) {
                dismiss()
                confirmDeleteSubtitleDialog(match.srtFile, relatedVideo = item.file)
            }

            addDialogButton(box, "关闭") { dismiss() }
            defaultFocus
        }
    }

    private fun showAlreadyBilingualSrtDialog(srtFile: File) {
        val videoCandidate = findMatchingVideoForZhSrt(srtFile)
        val header = buildString {
            append("文件：${srtFile.name}\n")
            append("路径：${srtFile.absolutePath}\n\n")
            append("该文件已是生成的双语字幕（.zh.srt），已拦截防止误点二次翻译。")
        }
        createVerticalButtonDialog(
            title = "已是双语字幕文件",
            headerText = header
        ) { box, dismiss ->
            val bPreview = addDialogButton(box, "👁 预览字幕内容", R.color.accent_blue, bold = true) {
                dismiss()
                showSubtitlePreviewDialog(srtFile)
            }
            if (videoCandidate != null) {
                addDialogButton(box, "▶ 播放对应视频 (${videoCandidate.name})", R.color.accent_green) {
                    dismiss()
                    launchExternalPlayer(videoCandidate)
                }
            }
            addDialogButton(box, "🔄 仍要重新翻译该字幕", R.color.accent_amber) {
                dismiss()
                val node = activeNode
                if (node == null) {
                    Toast.makeText(this, "尚未发现局域网算力节点", Toast.LENGTH_LONG).show()
                    return@addDialogButton
                }
                enqueueSingleWithChecks(node, srtFile, srtFile.name, isSubtitle = true, forceRegenerate = true)
            }
            addDialogButton(box, "🗑 删除此字幕文件", R.color.accent_danger) {
                dismiss()
                confirmDeleteSubtitleDialog(srtFile, relatedVideo = videoCandidate)
            }
            addDialogButton(box, "关闭") { dismiss() }
            bPreview
        }
    }

    private fun showSubtitlePreviewDialog(srtFile: File) {
        val preview = SubtitleIndexStore.readPreviewLines(srtFile, maxCues = 6)
        createVerticalButtonDialog(
            title = "字幕预览：${srtFile.name}",
            headerText = srtFile.absolutePath,
            previewText = preview
        ) { box, dismiss ->
            val bLoc = addDialogButton(box, "📂 导航到该字幕位置", R.color.accent_blue, bold = true) {
                dismiss()
                navigateToFile(srtFile)
            }
            addDialogButton(box, "关闭") { dismiss() }
            bLoc
        }
    }

    private fun findMatchingVideoForZhSrt(srtFile: File): File? {
        val dir = srtFile.parentFile ?: return null
        val lowerName = srtFile.name.lowercase()
        if (!lowerName.endsWith(".zh.srt")) return null
        val stem = srtFile.name.substring(0, srtFile.name.length - ".zh.srt".length)
        val exts = listOf("mkv", "mp4", "avi", "mov", "ts", "m2ts", "wmv", "webm", "flv")
        return exts.map { File(dir, "$stem.$it") }.firstOrNull { it.exists() }
    }

    // ----- 3. Generated history navigation center -----

    private fun showGeneratedHistoryDialog() {
        val records = SubtitleIndexStore.listAll(this)
        if (records.isEmpty()) {
            AlertDialog.Builder(this)
                .setTitle("已生成字幕导航")
                .setMessage("暂无已生成的字幕记录。生成双语字幕后会自动收录到这里，支持一键跳转定位与批量移入原盘。")
                .setPositiveButton("知道了", null)
                .show()
            return
        }

        val fallbackRecords = records.filter { !it.inSameDir && File(it.srtPath).exists() && File(it.sourcePath).exists() }
        val header = "共记录 ${records.size} 条已生成字幕" +
            if (fallbackRecords.isNotEmpty()) "（其中 ${fallbackRecords.size} 条暂存在备用目录，可一键移入原盘）" else "（全部已就绪）"

        createVerticalButtonDialog(
            title = "已生成字幕导航中心",
            headerText = header
        ) { box, dismiss ->
            var defaultFocus: View? = null

            if (fallbackRecords.isNotEmpty()) {
                val bMoveAll = addDialogButton(
                    box,
                    "🔓 一键移入所有暂存字幕到原视频盘 (${fallbackRecords.size} 条)",
                    R.color.accent_amber,
                    bold = true
                ) {
                    dismiss()
                    val firstTargetDir = File(fallbackRecords.first().sourcePath).parentFile
                    if (firstTargetDir != null && !SafStorageHelper.canWriteToDir(this, firstTargetDir)) {
                        launchSafAuthorization(
                            targetDir = firstTargetDir,
                            action = PendingSafAction.MoveAllFallbacks(firstTargetDir, fallbackRecords)
                        )
                    } else {
                        moveAllFallbacksAndReport(fallbackRecords)
                    }
                }
                defaultFocus = bMoveAll
            }

            records.take(30).forEach { rec ->
                val stateTag = if (rec.inSameDir) "✅同目录" else "⚠️暂存"
                val label = "$stateTag  ${rec.sourceName}  (${rec.subtitleCount}条)"
                val btn = addDialogButton(
                    box,
                    label,
                    if (rec.inSameDir) R.color.text_primary else R.color.accent_amber
                ) {
                    dismiss()
                    showHistoryRecordActionsDialog(rec)
                }
                if (defaultFocus == null) defaultFocus = btn
            }

            addDialogButton(box, "关闭") { dismiss() }
            defaultFocus
        }
    }

    private fun showHistoryRecordActionsDialog(rec: GeneratedSubtitleRecord) {
        val srtFile = File(rec.srtPath)
        val videoFile = File(rec.sourcePath)
        val fmt = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault())
        val header = buildString {
            append("原文件：${rec.sourceName}\n")
            append("状态：${if (rec.inSameDir) "✅ 已在原视频同目录" else "⚠️ 暂存在备用目录"}\n")
            append("条数：${rec.subtitleCount} 条 · 时间：${fmt.format(Date(rec.createdAtMs))}\n")
            append("字幕路径：${rec.srtPath}")
        }
        createVerticalButtonDialog(
            title = "字幕记录操作",
            headerText = header
        ) { box, dismiss ->
            var defaultFocus: View? = null

            if (!rec.inSameDir && srtFile.exists() && videoFile.exists()) {
                defaultFocus = addDialogButton(box, "🔓 授权写入原视频盘并移入", R.color.accent_amber, bold = true) {
                    dismiss()
                    val dir = videoFile.parentFile ?: return@addDialogButton
                    if (SafStorageHelper.canWriteToDir(this, dir)) {
                        moveSingleFallbackAndRefresh(videoFile, srtFile, reopenCompletion = false)
                    } else {
                        launchSafAuthorization(
                            targetDir = dir,
                            action = PendingSafAction.MoveFallback(dir, videoFile, srtFile, reopenCompletion = false)
                        )
                    }
                }
            }

            if (srtFile.exists()) {
                val bLocSrt = addDialogButton(box, "📂 导航到字幕所在目录", R.color.accent_blue, bold = rec.inSameDir) {
                    dismiss()
                    navigateToFile(srtFile)
                }
                if (defaultFocus == null) defaultFocus = bLocSrt

                addDialogButton(box, "👁 预览字幕内容") {
                    dismiss()
                    showSubtitlePreviewDialog(srtFile)
                }
            }

            if (videoFile.exists()) {
                addDialogButton(box, "🎬 导航到原视频目录") {
                    dismiss()
                    navigateToFile(videoFile)
                }
                addDialogButton(box, "▶ 直接播放原视频", R.color.accent_green) {
                    dismiss()
                    launchExternalPlayer(videoFile)
                }
            }

            if (srtFile.exists()) {
                addDialogButton(box, "🗑 删除此字幕文件", R.color.accent_danger) {
                    dismiss()
                    confirmDeleteSubtitleDialog(srtFile, relatedVideo = videoFile.takeIf { it.exists() })
                }
            }

            addDialogButton(box, "返回历史列表") {
                dismiss()
                showGeneratedHistoryDialog()
            }
            defaultFocus
        }
    }

    // ----- 3b. Long-press & menu subtitle deletion -----

    private fun onItemLongPressed(item: MediaItem): Boolean {
        if (item.isParentNav || item.isDirectory) return false
        if (item.isSubtitle) {
            confirmDeleteSubtitleDialog(item.file, relatedVideo = null)
            return true
        }
        val match = SubtitleIndexStore.findExistingSubtitle(this, item.file)
        if (match != null) {
            confirmDeleteSubtitleDialog(match.srtFile, relatedVideo = item.file)
        } else {
            Toast.makeText(
                this,
                "该视频暂无已生成的字幕（长按仅删除字幕，不会误删视频）",
                Toast.LENGTH_SHORT
            ).show()
        }
        return true
    }

    private fun confirmDeleteSubtitleDialog(srtFile: File, relatedVideo: File?) {
        if (!SafStorageHelper.isSubtitleFile(srtFile)) {
            Toast.makeText(this, "安全限制：仅允许删除字幕文件", Toast.LENGTH_SHORT).show()
            return
        }
        val header = buildString {
            append("将要删除字幕：${srtFile.name}\n")
            append("路径：${srtFile.absolutePath}\n\n")
            append("安全提示：此操作仅删除字幕文件并清理历史记录，绝不会删除原视频文件。")
        }
        createVerticalButtonDialog(
            title = "🗑 确认删除字幕文件",
            headerText = header
        ) { box, dismiss ->
            val bConfirm = addDialogButton(
                box,
                "🗑 确认删除字幕（不可撤销）",
                R.color.accent_danger,
                bold = true
            ) {
                dismiss()
                executeDeleteSubtitle(srtFile, relatedVideo)
            }
            val bCancel = addDialogButton(box, "取消") { dismiss() }
            bCancel.also { bConfirm.requestFocus() }
        }
    }

    private fun executeDeleteSubtitle(srtFile: File, relatedVideo: File?) {
        lifecycleScope.launch {
            val (localOk, localErr) = withContext(Dispatchers.IO) {
                SafStorageHelper.deleteSubtitleLocalOrSaf(this@MainActivity, srtFile)
            }
            var finalOk = localOk
            var errMsg = localErr
            var deletedVia = if (localOk) "本机/SAF" else ""

            if (!finalOk) {
                val node = activeNode
                if (node != null) {
                    val smbRes = client.requestSmbDeleteSubtitle(node, srtFile.absolutePath, getDeviceLanIp())
                    smbRes.onSuccess {
                        finalOk = true
                        deletedVia = "电脑 SMB"
                    }.onFailure { smbErr ->
                        errMsg = "${localErr ?: "本地无删除权限"}；SMB 删除也失败：${smbErr.message}"
                    }
                }
            }

            if (finalOk) {
                SubtitleIndexStore.removeByPaths(
                    this@MainActivity,
                    srtFile.absolutePath,
                    relatedVideo?.absolutePath
                )
                if (lastSrtFile != null &&
                    SafStorageHelper.normalizePath(lastSrtFile!!.absolutePath) == SafStorageHelper.normalizePath(srtFile.absolutePath)
                ) {
                    lastSrtFile = null
                    btnLocateSrt.visibility = View.GONE
                }
                currentDir?.let { refreshCurrentDirInPlace(it) }
                Toast.makeText(
                    this@MainActivity,
                    "✓ 已通过${deletedVia}删除字幕：${srtFile.name}",
                    Toast.LENGTH_SHORT
                ).show()
            } else {
                Toast.makeText(
                    this@MainActivity,
                    "删除失败：${errMsg ?: "未知错误"}",
                    Toast.LENGTH_LONG
                ).show()
            }
        }
    }

    // ----- 3c. Online version update & release announcement dialog -----

    private fun getUpdateUrl(): String {
        return prefs.getString(KEY_UPDATE_URL, null)
            ?.trim()
            ?.ifEmpty { com.livesub.tv.protocol.UpdateChecker.DEFAULT_UPDATE_URL }
            ?: com.livesub.tv.protocol.UpdateChecker.DEFAULT_UPDATE_URL
    }

    private fun maybeShowReleaseAnnouncementOnce() {
        val lastSeen = prefs.getInt(KEY_LAST_SEEN_VERSION_CODE, 0)
        if (lastSeen < com.livesub.tv.protocol.UpdateChecker.CURRENT_VERSION_CODE) {
            prefs.edit()
                .putInt(KEY_LAST_SEEN_VERSION_CODE, com.livesub.tv.protocol.UpdateChecker.CURRENT_VERSION_CODE)
                .apply()
            showUpdateAndAnnouncementDialog(autoCheck = false)
        }
    }

    private fun showUpdateAndAnnouncementDialog(
        autoCheck: Boolean,
        remoteResult: com.livesub.tv.protocol.UpdateCheckResult? = null
    ) {
        val header = buildString {
            append("当前版本：v${com.livesub.tv.protocol.UpdateChecker.CURRENT_VERSION}\n")
            if (remoteResult != null) {
                append("在线检测：${remoteResult.message}")
            } else if (autoCheck) {
                append("正在检查在线新版本...")
            } else {
                append("点击「立即检查在线更新」拉取最新 Release 与修复公告。")
            }
        }
        val notes = if (remoteResult != null && remoteResult.hasUpdate && remoteResult.releaseNotes.isNotBlank()) {
            "🆕 新版本 ${remoteResult.latestVersion} 更新与修复公告：\n${remoteResult.releaseNotes}\n\n" +
                "────────────────\n" +
                com.livesub.tv.protocol.UpdateChecker.CURRENT_CHANGELOG
        } else {
            com.livesub.tv.protocol.UpdateChecker.CURRENT_CHANGELOG
        }

        val dlg = createVerticalButtonDialog(
            title = "📣 版本更新与公告栏",
            headerText = header,
            previewText = notes
        ) { box, dismiss ->
            var focusTarget: View? = null
            if (remoteResult != null && remoteResult.hasUpdate && remoteResult.downloadUrl.isNotBlank()) {
                focusTarget = addDialogButton(
                    box,
                    "⬇ 打开新版下载页面 (${remoteResult.latestVersion})",
                    R.color.accent_amber,
                    bold = true
                ) {
                    dismiss()
                    openSafeExternalUrl(remoteResult.downloadUrl)
                }
            }

            val bCheck = addDialogButton(
                box,
                "🔄 立即检查在线更新",
                R.color.accent_blue,
                bold = remoteResult == null || !remoteResult.hasUpdate
            ) {
                dismiss()
                Toast.makeText(this, "正在检查在线更新...", Toast.LENGTH_SHORT).show()
                lifecycleScope.launch {
                    val res = com.livesub.tv.protocol.UpdateChecker.checkOnlineUpdate(getUpdateUrl())
                    showUpdateAndAnnouncementDialog(autoCheck = false, remoteResult = res)
                }
            }
            if (focusTarget == null) focusTarget = bCheck

            addDialogButton(box, "⚙ 设置更新源地址") {
                dismiss()
                showEditUpdateUrlDialog()
            }
            addDialogButton(box, "关闭") { dismiss() }
            focusTarget
        }
        if (autoCheck) {
            lifecycleScope.launch {
                val res = com.livesub.tv.protocol.UpdateChecker.checkOnlineUpdate(getUpdateUrl())
                if (dlg.isShowing) dlg.dismiss()
                showUpdateAndAnnouncementDialog(autoCheck = false, remoteResult = res)
            }
        }
    }

    private fun openSafeExternalUrl(url: String) {
        if (!com.livesub.tv.protocol.UpdateChecker.isSafePublicHttpsUrl(url)) {
            Toast.makeText(this, "无效或非 HTTPS 下载链接", Toast.LENGTH_LONG).show()
            return
        }
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
        if (!tryStartActivity(intent)) {
            AlertDialog.Builder(this)
                .setTitle("请在手机或电脑打开下载")
                .setMessage("电视未安装浏览器，请在电脑或手机访问：\n\n$url")
                .setPositiveButton("知道了", null)
                .show()
        }
    }

    private fun showEditUpdateUrlDialog() {
        val input = EditText(this).apply {
            setText(getUpdateUrl())
            hint = "https://api.github.com/repos/owner/repo/releases/latest"
            setSingleLine(true)
            setTextColor(ContextCompat.getColor(this@MainActivity, R.color.text_primary))
        }
        AlertDialog.Builder(this)
            .setTitle("设置更新源地址 (HTTPS)")
            .setView(input)
            .setPositiveButton("保存") { _, _ ->
                val url = input.text.toString().trim()
                if (url.isEmpty() || com.livesub.tv.protocol.UpdateChecker.isSafePublicHttpsUrl(url)) {
                    prefs.edit().putString(KEY_UPDATE_URL, url).apply()
                    Toast.makeText(this, "更新源已保存", Toast.LENGTH_SHORT).show()
                } else {
                    Toast.makeText(this, "仅支持公网 https:// 更新源地址", Toast.LENGTH_LONG).show()
                }
            }
            .setNeutralButton("恢复默认") { _, _ ->
                prefs.edit().remove(KEY_UPDATE_URL).apply()
                Toast.makeText(this, "已恢复默认更新源", Toast.LENGTH_SHORT).show()
            }
            .setNegativeButton("取消", null)
            .show()
    }

    // ----- 4. Background batch queue & pre-checks -----

    private fun showBatchQueueDialog() {
        val snap = lastQueueSnapshot
        val curDir = currentDir
        val untranslatedInDir = if (curDir != null) {
            StorageScanner.listUntranslatedVideosInDir(curDir) { f ->
                SubtitleIndexStore.findExistingSubtitle(this, f)
            }
        } else {
            emptyList()
        }

        val pendingCount = snap.items.count { it.status == QueueItemStatus.PENDING }
        val runningCount = snap.items.count { it.status == QueueItemStatus.RUNNING }
        val doneCount = snap.items.count { it.status == QueueItemStatus.DONE }
        val failedCount = snap.items.count { it.status == QueueItemStatus.FAILED }

        val header = buildString {
            append("后台队列状态：运行中 $runningCount · 等待中 $pendingCount · 已完成 $doneCount · 失败 $failedCount\n")
            if (curDir != null) {
                append("当前目录未翻译视频：${untranslatedInDir.size} 集（会自动跳过已有字幕）\n")
            }
            append("说明：开启队列后，可直接切去全屏看当前集，后台会继续自动处理后续剧集。")
        }

        createVerticalButtonDialog(
            title = "批量处理与后台队列",
            headerText = header
        ) { box, dismiss ->
            var defaultFocus: View? = null

            if (untranslatedInDir.isNotEmpty()) {
                defaultFocus = addDialogButton(
                    box,
                    "⚡ 批量加入当前目录全部生肉 (${untranslatedInDir.size} 集)",
                    R.color.accent_green,
                    bold = true
                ) {
                    dismiss()
                    enqueueBatchWithPreChecks(untranslatedInDir, playAfterVideo = null)
                }

                addDialogButton(box, "☑ 多选当前目录视频加入队列", R.color.accent_blue) {
                    dismiss()
                    showMultiSelectBatchDialog(untranslatedInDir)
                }
            }

            if (failedCount > 0) {
                addDialogButton(box, "🔁 重试所有失败任务 ($failedCount 条)", R.color.accent_amber) {
                    dismiss()
                    val node = activeNode ?: SubtitleQueueManager.activeNode
                    if (node == null) {
                        Toast.makeText(this, "未连接局域网算力节点", Toast.LENGTH_LONG).show()
                        return@addDialogButton
                    }
                    val count = SubtitleQueueManager.retryFailed(this, node)
                    Toast.makeText(this, "已重新排队 $count 条失败任务", Toast.LENGTH_SHORT).show()
                }
            }

            if (pendingCount > 0) {
                addDialogButton(box, "🗑 清空等待中的队列 ($pendingCount 条)", R.color.accent_amber) {
                    dismiss()
                    SubtitleQueueManager.clearPending()
                    Toast.makeText(this, "已清空等待队列（当前运行项将继续完成）", Toast.LENGTH_SHORT).show()
                }
            }

            if (doneCount > 0 || failedCount > 0) {
                addDialogButton(box, "清理已完成 / 已失败记录") {
                    dismiss()
                    SubtitleQueueManager.clearFinished()
                }
            }

            // List individual queue items
            snap.items.takeLast(20).reversed().forEach { qi ->
                val tag = when (qi.status) {
                    QueueItemStatus.RUNNING -> "⏳ ${qi.progress}%"
                    QueueItemStatus.PENDING -> "🕒 等待"
                    QueueItemStatus.DONE -> if (qi.inSameDir) "✅ 完成" else "⚠ 暂存"
                    QueueItemStatus.FAILED -> "❌ 失败"
                    QueueItemStatus.SKIPPED -> "⏭ 跳过"
                    QueueItemStatus.CANCELLED -> "⊘ 取消"
                }
                val btn = addDialogButton(box, "$tag  ${qi.displayName}") {
                    if (qi.status == QueueItemStatus.PENDING) {
                        dismiss()
                        AlertDialog.Builder(this)
                            .setTitle("取消排队？")
                            .setMessage("确定从等待队列移除：${qi.displayName}？")
                            .setPositiveButton("移除") { _, _ ->
                                SubtitleQueueManager.cancelItem(qi.id)
                            }
                            .setNegativeButton("保留", null)
                            .show()
                    } else if (qi.status == QueueItemStatus.DONE && qi.savedSrtPath != null) {
                        dismiss()
                        showJobCompletionDialog(qi)
                    } else {
                        Toast.makeText(this, qi.detail, Toast.LENGTH_LONG).show()
                    }
                }
                if (defaultFocus == null) defaultFocus = btn
            }

            addDialogButton(box, "关闭") { dismiss() }
            defaultFocus
        }
    }

    private fun showMultiSelectBatchDialog(candidates: List<File>) {
        val names = candidates.map { it.name }.toTypedArray()
        val checked = BooleanArray(candidates.size) { true }
        AlertDialog.Builder(this)
            .setTitle("多选加入后台队列（已排除已有字幕）")
            .setMultiChoiceItems(names, checked) { _, which, isChecked ->
                checked[which] = isChecked
            }
            .setPositiveButton("加入队列并开始") { _, _ ->
                val selected = candidates.filterIndexed { idx, _ -> checked[idx] }
                if (selected.isEmpty()) {
                    Toast.makeText(this, "未选择任何视频", Toast.LENGTH_SHORT).show()
                } else {
                    enqueueBatchWithPreChecks(selected, playAfterVideo = null)
                }
            }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun enqueueBatchWithPreChecks(videos: List<File>, playAfterVideo: File?) {
        val node = activeNode
        if (node == null) {
            Toast.makeText(this, "尚未发现局域网算力节点，请确认电脑已启动 LiveSubNode.exe", Toast.LENGTH_LONG).show()
            return
        }

        val skippedExisting = videos.count { SubtitleIndexStore.findExistingSubtitle(this, it) != null }
        val freshVideos = videos.filter { SubtitleIndexStore.findExistingSubtitle(this, it) == null }
        if (skippedExisting > 0) {
            Toast.makeText(this, "已自动跳过 $skippedExisting 集已有字幕的视频", Toast.LENGTH_SHORT).show()
        }
        if (freshVideos.isEmpty()) {
            Toast.makeText(this, "没有需要新增处理的未翻译剧集", Toast.LENGTH_SHORT).show()
            playAfterVideo?.let { launchExternalPlayer(it) }
            return
        }

        // Pre-check 1: Non-silent direct stream check if any video > 180 MB and direct mode is off
        val largeVideos = freshVideos.filter { it.length() > AudioTrackExtractor.FALLBACK_MAX_BYTES }
        if (largeVideos.isNotEmpty() && !isDirectModeEnabled()) {
            val totalSize = largeVideos.sumOf { it.length() }
            AlertDialog.Builder(this)
                .setTitle("队列包含 ${largeVideos.size} 个超大文件")
                .setMessage(
                    "待排队的 ${freshVideos.size} 集中有 ${largeVideos.size} 集超过 180 MB（共 ${formatSize(totalSize)}）。\n\n" +
                        "建议为本批队列开启「局域网直读模式」，由电脑按需拉取内嵌字幕或音轨。\n\n" +
                        "出于安全考虑，绝不会后台静默开启。"
                )
                .setPositiveButton("本次队列开启直读并继续") { _, _ ->
                    checkWritePermissionThenEnqueue(node, freshVideos, allowDirect = true, playAfterVideo = playAfterVideo)
                }
                .setNeutralButton("始终开启直读并继续") { _, _ ->
                    prefs.edit().putBoolean(KEY_DIRECT_MODE, true).apply()
                    refreshDirectModeButton()
                    checkWritePermissionThenEnqueue(node, freshVideos, allowDirect = true, playAfterVideo = playAfterVideo)
                }
                .setNegativeButton("取消", null)
                .show()
            return
        }

        checkWritePermissionThenEnqueue(
            node = node,
            videos = freshVideos,
            allowDirect = isDirectModeEnabled(),
            playAfterVideo = playAfterVideo
        )
    }

    private fun checkWritePermissionThenEnqueue(
        node: DiscoveredNode,
        videos: List<File>,
        allowDirect: Boolean,
        playAfterVideo: File?
    ) {
        val targetDir = videos.firstOrNull()?.parentFile
        if (targetDir != null && !SafStorageHelper.canWriteToDir(this, targetDir)) {
            val action = PendingSafAction.ContinueBatchEnqueue(
                targetDir = targetDir,
                node = node,
                videos = videos,
                allowDirect = allowDirect,
                playAfterVideo = playAfterVideo
            )
            AlertDialog.Builder(this)
                .setTitle("建议先授权写入当前视频盘")
                .setMessage(
                    "目标目录：${targetDir.absolutePath}\n\n" +
                        "当前暂未获得该磁盘的直接写入权限。建议先授权一次，后台处理完的 ${videos.size} 集字幕都会自动落入视频同目录（播放器可直接自动加载）。"
                )
                .setPositiveButton("🔓 先授权写入此盘（推荐）") { _, _ ->
                    launchSafAuthorization(targetDir, action)
                }
                .setNeutralButton("先暂存到 Download/LiveSub") { _, _ ->
                    performBatchEnqueue(node, videos, allowDirect, playAfterVideo)
                }
                .setNegativeButton("取消", null)
                .show()
            return
        }

        performBatchEnqueue(node, videos, allowDirect, playAfterVideo)
    }

    private fun promptFallbackAfterSafDenied(action: PendingSafAction.ContinueBatchEnqueue) {
        AlertDialog.Builder(this)
            .setTitle("未授权原盘写入")
            .setMessage("是否先将这 ${action.videos.size} 集的字幕生成到备用目录 /storage/emulated/0/Download/LiveSub？后续仍可一键移入原盘。")
            .setPositiveButton("暂存并开始队列") { _, _ ->
                performBatchEnqueue(action.node, action.videos, action.allowDirect, action.playAfterVideo)
            }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun performBatchEnqueue(
        node: DiscoveredNode,
        videos: List<File>,
        allowDirect: Boolean,
        playAfterVideo: File?
    ) {
        val requests = videos.map { file ->
            BatchQueueRequest(
                file = file,
                displayName = file.name,
                isSubtitle = false,
                allowDirectStream = allowDirect,
                forceRegenerate = false
            )
        }
        val added = SubtitleQueueManager.enqueue(this, node, requests)
        Toast.makeText(
            this,
            "已将 $added 集加入后台队列，观影时将自动逐集生成字幕",
            Toast.LENGTH_LONG
        ).show()
        if (playAfterVideo != null) {
            launchExternalPlayer(playAfterVideo)
        }
    }

    // ----- External player (Auto native / Manual picker + Remember choice) & manual IP -----

    private fun refreshPlayModeButton() {
        val prefs = PlayerManager.loadPrefs(this)
        val (label, colorRes) = when {
            prefs.mode == PlaybackMode.AUTO_NATIVE -> "播放: 自动" to R.color.accent_green
            !prefs.manualLabel.isNullOrBlank() -> "播放: 手动" to R.color.accent_blue
            else -> "播放: 手动" to R.color.text_primary
        }
        if (btnPlayMode.text.toString() != label) {
            btnPlayMode.text = label
            btnPlayMode.setTextColor(ContextCompat.getColor(this, colorRes))
        }
    }

    private fun showPlaybackSettingsDialog() {
        val prefs = PlayerManager.loadPrefs(this)
        val probeFile = lastVideoFile ?: File("/storage/emulated/0/probe.mkv")
        val players = PlayerManager.probeInstalledPlayers(this, probeFile)
        val bestNative = PlayerManager.pickBestNativePlayer(players)

        val modeText = if (prefs.mode == PlaybackMode.AUTO_NATIVE) "自动模式（优先系统自带播放器）" else "手动模式（自选播放器）"
        val rememberText = if (prefs.dontAskAgain) "已记住（直接拉起，不再弹窗询问）" else "每次询问"
        val savedPlayerText = prefs.manualLabel?.let { "\n已选手动播放器：$it" }.orEmpty()
        val nativeText = bestNative?.label ?: "未检测到"
        val header = "当前模式：$modeText\n询问策略：$rememberText$savedPlayerText\n探测到本机自带播放器：$nativeText（共 ${players.size} 个可选应用）"

        createVerticalButtonDialog(
            title = "本地播放器设置",
            headerText = header
        ) { box, dismiss ->
            val bAuto = addDialogButton(box, "⚡ 设为自动模式（优先自带播放器，不再询问）", R.color.accent_green, bold = true) {
                PlayerManager.savePrefs(this, prefs.copy(mode = PlaybackMode.AUTO_NATIVE, dontAskAgain = true))
                refreshPlayModeButton()
                dismiss()
                Toast.makeText(this, "已设为自动模式：优先拉起 $nativeText", Toast.LENGTH_SHORT).show()
            }
            addDialogButton(box, "🎛 设为手动模式（从全部已安装播放器选择）", R.color.accent_blue) {
                dismiss()
                showManualPlayerPickerDialog(
                    videoFile = lastVideoFile,
                    srtFile = lastSrtFile,
                    players = players,
                    rememberChoice = true,
                    launchAfterPick = false
                )
            }
            addDialogButton(box, "🔄 每次播放都弹出询问框（重置记住的选择）", R.color.accent_amber) {
                PlayerManager.savePrefs(this, prefs.copy(dontAskAgain = false))
                refreshPlayModeButton()
                dismiss()
                Toast.makeText(this, "已重置：下次播放时将弹出模式选择框", Toast.LENGTH_SHORT).show()
            }
            addDialogButton(box, "关闭") { dismiss() }
            bAuto
        }
    }

    private fun launchExternalPlayer(videoFile: File, explicitSrt: File? = null) {
        val srtFile = explicitSrt?.takeIf { it.exists() && it.length() > 0L }
            ?: SubtitleIndexStore.findExistingSubtitle(this, videoFile)?.srtFile?.takeIf {
                it.exists() && it.length() > 0L
            }
        val players = PlayerManager.probeInstalledPlayers(this, videoFile)
        if (players.isEmpty()) {
            AlertDialog.Builder(this)
                .setTitle("未检测到视频播放器")
                .setMessage("当前电视未找到可用的视频播放应用，请先安装 Kodi、VLC、Nova 或 MX Player 后再试。")
                .setPositiveButton("知道了", null)
                .show()
            return
        }

        val prefs = PlayerManager.loadPrefs(this)
        if (prefs.dontAskAgain) {
            if (prefs.mode == PlaybackMode.AUTO_NATIVE) {
                val target = PlayerManager.pickBestNativePlayer(players) ?: players.first()
                performPlayerLaunch(videoFile, srtFile, target, fallbackPlayers = players)
                return
            } else {
                val saved = players.firstOrNull {
                    it.packageName == prefs.manualPackage &&
                        (prefs.manualActivity == null || it.activityName == prefs.manualActivity)
                } ?: players.firstOrNull { it.packageName == prefs.manualPackage }
                if (saved != null) {
                    performPlayerLaunch(videoFile, srtFile, saved, fallbackPlayers = players)
                    return
                }
                Toast.makeText(this, "上次选择的播放器已卸载，请重新选择", Toast.LENGTH_SHORT).show()
            }
        }

        showPlaybackModeDialog(videoFile, srtFile, players, prefs)
    }

    private fun showPlaybackModeDialog(
        videoFile: File,
        srtFile: File?,
        players: List<InstalledPlayer>,
        prefs: PlaybackPrefs
    ) {
        val bestNative = PlayerManager.pickBestNativePlayer(players) ?: players.first()
        val outer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(22), dp(14), dp(22), dp(16))
        }

        val srtHint = if (srtFile != null) {
            "字幕状态：已匹配 ${srtFile.name}"
        } else {
            "字幕状态：暂未检测到同名 .zh.srt"
        }
        val tvHeader = TextView(this).apply {
            text = "影片：${videoFile.name}\n$srtHint\n探测到本机自带播放器：${bestNative.label}（共 ${players.size} 个应用可选）"
            setTextColor(ContextCompat.getColor(this@MainActivity, R.color.text_primary))
            textSize = 14f
            setLineSpacing(dp(2).toFloat(), 1.15f)
        }
        outer.addView(tvHeader)

        val cbRemember = CheckBox(this).apply {
            text = "记住我的选择，以后不再每次询问"
            isChecked = prefs.dontAskAgain
            isFocusable = true
            isFocusableInTouchMode = false
            setTextColor(ContextCompat.getColor(this@MainActivity, R.color.text_secondary))
            textSize = 14f
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(10)
                bottomMargin = dp(10)
            }
        }
        outer.addView(cbRemember)

        val btnBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        outer.addView(btnBox)

        val dialog = AlertDialog.Builder(this)
            .setTitle("选择本地播放模式")
            .setView(ScrollView(this).apply { addView(outer) })
            .create()

        val bAuto = addDialogButton(
            btnBox,
            "⚡ 自动模式：${bestNative.label}（推荐）",
            R.color.accent_green,
            bold = true
        ) {
            PlayerManager.savePrefs(
                this,
                prefs.copy(
                    mode = PlaybackMode.AUTO_NATIVE,
                    dontAskAgain = cbRemember.isChecked
                )
            )
            refreshPlayModeButton()
            dialog.dismiss()
            performPlayerLaunch(videoFile, srtFile, bestNative, players)
        }

        addDialogButton(
            btnBox,
            "🎛 手动模式：选择其他播放器（含 Plex / Kodi 等）",
            R.color.accent_blue
        ) {
            val remember = cbRemember.isChecked
            dialog.dismiss()
            showManualPlayerPickerDialog(
                videoFile = videoFile,
                srtFile = srtFile,
                players = players,
                rememberChoice = remember,
                launchAfterPick = true
            )
        }

        addDialogButton(btnBox, "关闭") { dialog.dismiss() }
        dialog.setOnShowListener { bAuto.requestFocus() }
        dialog.show()
    }

    private fun showManualPlayerPickerDialog(
        videoFile: File?,
        srtFile: File?,
        players: List<InstalledPlayer>,
        rememberChoice: Boolean,
        launchAfterPick: Boolean
    ) {
        if (players.isEmpty()) {
            Toast.makeText(this, "未探测到可用播放器", Toast.LENGTH_SHORT).show()
            return
        }
        val header = if (rememberChoice) {
            "选择后将保存为手动模式默认播放器（随时可在顶部「播放」按钮重置）："
        } else {
            "请选择要使用的播放器（本次有效）："
        }
        createVerticalButtonDialog(
            title = "选择已安装的视频播放器",
            headerText = header
        ) { box, dismiss ->
            var firstBtn: View? = null
            for (p in players) {
                val tag = when {
                    p.launchOnlyApp -> "打开应用"
                    p.isSystemApp || p.nativeScore >= 850 -> "系统自带"
                    else -> "第三方"
                }
                val btn = addDialogButton(
                    box,
                    "[$tag]  ${p.label}",
                    if (tag == "系统自带") R.color.accent_green else R.color.text_primary,
                    bold = (firstBtn == null)
                ) {
                    val prevPrefs = PlayerManager.loadPrefs(this)
                    PlayerManager.savePrefs(
                        this,
                        prevPrefs.copy(
                            mode = PlaybackMode.MANUAL_PICKER,
                            dontAskAgain = rememberChoice,
                            manualPackage = p.packageName,
                            manualActivity = p.activityName,
                            manualLabel = p.label
                        )
                    )
                    refreshPlayModeButton()
                    dismiss()
                    if (launchAfterPick && videoFile != null) {
                        performPlayerLaunch(videoFile, srtFile, p, players)
                    } else {
                        Toast.makeText(this, "已设为默认播放器：${p.label}", Toast.LENGTH_SHORT).show()
                    }
                }
                if (firstBtn == null) firstBtn = btn
            }
            addDialogButton(box, "取消") { dismiss() }
            firstBtn
        }
    }

    private fun performPlayerLaunch(
        videoFile: File,
        srtFile: File?,
        player: InstalledPlayer,
        fallbackPlayers: List<InstalledPlayer>
    ) {
        val res = PlayerManager.launchWithPlayer(this, videoFile, srtFile, player)
        res.onSuccess {
            if (player.launchOnlyApp) {
                Toast.makeText(
                    this,
                    "已打开 ${player.label}（该应用不支持直接传文件路径，请在应用内选择影片）",
                    Toast.LENGTH_LONG
                ).show()
            } else {
                Toast.makeText(this, "正在使用 ${player.label} 播放...", Toast.LENGTH_SHORT).show()
            }
        }.onFailure { err ->
            AlertDialog.Builder(this)
                .setTitle("拉起 ${player.label} 失败")
                .setMessage("原因：${err.message ?: "无法播放"}\n\n建议切换其他已安装的播放器重试。")
                .setPositiveButton("手动选择其他播放器") { _, _ ->
                    showManualPlayerPickerDialog(
                        videoFile = videoFile,
                        srtFile = srtFile,
                        players = fallbackPlayers.filterNot {
                            it.packageName == player.packageName && it.activityName == player.activityName
                        },
                        rememberChoice = false,
                        launchAfterPick = true
                    )
                }
                .setNegativeButton("取消", null)
                .show()
        }
    }

    private fun showManualIpDialog() {
        val input = EditText(this).apply {
            hint = "例如：192.168.2.100"
            setSingleLine()
        }
        AlertDialog.Builder(this)
            .setTitle("手动连接 PC 算力节点")
            .setView(input)
            .setPositiveButton("连接") { _, _ ->
                val host = input.text.toString().trim()
                if (host.isEmpty()) return@setPositiveButton
                tvNodeStatus.text = "正在探测 http://$host:$SUBNODE_HTTP_PORT ..."
                lifecycleScope.launch {
                    val res = client.probe(host, SUBNODE_HTTP_PORT)
                    res.onSuccess { node ->
                        discoverer.registerManualNode(node)
                        activeNode = node
                        SubtitleQueueManager.activeNode = node
                        tvNodeStatus.text = "已手动连接：${node.summaryLabel()}"
                        tvNodeStatus.setTextColor(ContextCompat.getColor(this@MainActivity, R.color.accent_green))
                    }.onFailure { err ->
                        Toast.makeText(this@MainActivity, "连接失败: ${err.message}", Toast.LENGTH_LONG).show()
                        tvNodeStatus.text = "手动连接失败 ($host)"
                    }
                }
            }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun formatSize(bytes: Long): String {
        val gb = bytes / (1024.0 * 1024.0 * 1024.0)
        if (gb >= 1.0) return String.format(Locale.US, "%.2f GB", gb)
        val mb = bytes / (1024.0 * 1024.0)
        return String.format(Locale.US, "%.1f MB", mb)
    }

    private fun dp(value: Int): Int =
        (value * resources.displayMetrics.density).toInt()

    // ----- RecyclerView Adapter -----

    private class MediaAdapter(
        private val data: List<MediaItem>,
        private val onClick: (MediaItem) -> Unit,
        private val onLongClick: (MediaItem) -> Boolean
    ) : RecyclerView.Adapter<MediaAdapter.VH>() {

        var highlightedPath: String? = null
        var queueStatusByPath: Map<String, QueueItemStatus> = emptyMap()

        class VH(view: View) : RecyclerView.ViewHolder(view) {
            val tvIcon: TextView = view.findViewById(R.id.tvIcon)
            val tvName: TextView = view.findViewById(R.id.tvName)
            val tvBadge: TextView = view.findViewById(R.id.tvBadge)
        }

        override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): VH {
            val v = LayoutInflater.from(parent.context).inflate(R.layout.item_media, parent, false)
            return VH(v)
        }

        override fun onBindViewHolder(holder: VH, position: Int) {
            val item = data[position]
            val ctx = holder.itemView.context
            val normPath = SafStorageHelper.normalizePath(item.file.absolutePath)
            val isHighlighted = !item.isParentNav && highlightedPath != null && normPath == highlightedPath
            val queueStatus = if (!item.isParentNav && !item.isDirectory) queueStatusByPath[normPath] else null

            holder.tvIcon.text = when {
                item.isParentNav -> "↩"
                item.isDirectory -> "📁"
                item.isSubtitle -> "📄"
                else -> "🎬"
            }

            holder.tvName.text = if (isHighlighted) "★ ${item.displayName}" else item.displayName
            holder.tvName.setTextColor(
                ContextCompat.getColor(
                    ctx,
                    if (isHighlighted) R.color.accent_blue else R.color.text_primary
                )
            )
            holder.tvName.setTypeface(null, if (isHighlighted) Typeface.BOLD else Typeface.NORMAL)

            val (badgeText, badgeColorRes) = when (queueStatus) {
                QueueItemStatus.RUNNING -> "生成中" to R.color.accent_blue
                QueueItemStatus.PENDING -> "队列中" to R.color.accent_blue
                else -> when (item.subtitleState) {
                    SubtitleState.SAME_DIR -> item.badge to R.color.accent_green
                    SubtitleState.FALLBACK_DIR -> item.badge to R.color.accent_amber
                    SubtitleState.IS_BILINGUAL_SRT -> item.badge to R.color.accent_green
                    SubtitleState.IS_FOREIGN_SRT -> item.badge to R.color.text_secondary
                    SubtitleState.NONE -> item.badge to R.color.text_secondary
                }
            }
            holder.tvBadge.text = if (isHighlighted && queueStatus == null) "定位 · $badgeText" else badgeText
            holder.tvBadge.setTextColor(
                ContextCompat.getColor(
                    ctx,
                    if (isHighlighted && queueStatus == null) R.color.accent_blue else badgeColorRes
                )
            )

            holder.itemView.setOnClickListener { onClick(item) }
            holder.itemView.setOnLongClickListener { onLongClick(item) }
        }

        override fun getItemCount(): Int = data.size

        override fun getItemId(position: Int): Long {
            val key = itemStableKey(data[position])
            var hash = -0x340d631b7bdddcdbL // FNV-1a 64-bit offset basis
            for (ch in key) {
                hash = hash xor ch.code.toLong()
                hash *= 0x100000001b3L
            }
            return hash
        }
    }

    companion object {
        private const val PREFS_NAME = "livesub_tv_prefs"
        private const val KEY_DIRECT_MODE = "direct_stream_enabled"
        private const val KEY_AUTO_PROMPT_LARGE = "auto_prompt_large_direct"
        private const val KEY_UPDATE_URL = "update_manifest_url"
        private const val KEY_LAST_SEEN_VERSION_CODE = "last_seen_version_code"

        private fun itemStableKey(item: MediaItem): String {
            val prefix = if (item.isParentNav) "UP:" else "ITEM:"
            return prefix + SafStorageHelper.normalizePath(item.file.absolutePath)
        }
    }
}
