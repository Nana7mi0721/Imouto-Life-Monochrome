package com.inusuku.imoutolife

import android.content.BroadcastReceiver
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.display.DisplayManager
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.nio.file.Files
import java.util.UUID
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

/**
 * Minimal GameActivity host for the pure-Rust `wolf_shell` native library.
 *
 * Responsibilities intentionally kept thin in Kotlin:
 * 1. Load `libwolf_shell.so` before `GameActivity` enters `android_main`.
 * 2. Configure edge-to-edge sticky immersive bars and expose `WindowInsetsCompat`
 *    safe-area insets to Rust via JNI.
 * 3. Manage Android `AudioManager` audio focus and `ACTION_AUDIO_BECOMING_NOISY`
 *    (headphone unplug) pause/resume hooks.
 * 4. Bridge Storage Access Framework (`OpenDocument` / `CreateDocument`) save
 *    archive import/export pickers without requesting broad storage permissions.
 * 5. Report supported display refresh rates and apply target frame rate requests.
 */
class MainActivity : GameActivity() {

    companion object {
        private const val TAG = "ImoutoLifeShell"
        // Hard cap on streamed SAF save transfers (64 MiB) to bound disk and I/O work.
        private const val MAX_SAF_TRANSFER_BYTES = 64L * 1024L * 1024L
        private const val SAF_IO_BUFFER_BYTES = 16 * 1024
        private const val MAX_IMPORT_DISPLAY_NAME_CHARS = 128
        private const val MAX_IMPORT_EXTENSION_CHARS = 16
        private const val DEFAULT_IMPORT_DISPLAY_NAME = "imported.sav"
        private const val SAF_IMPORT_STAGING_NAME = "saf_import_staging.tmp"
        private const val SAF_IMPORT_STAGING_PART_NAME = "saf_import_staging.tmp.part"
        private const val SAF_EXPORT_STAGING_NAME = "saf_export_pending.tmp"
        private const val SAF_IMPORT_STAGING_PREFIX = "saf_import_staging_"
        private const val SAF_EXPORT_STAGING_PREFIX = "saf_export_pending_"
        private const val STATE_PENDING_EXPORT_PATH = "wolf_shell_pending_export_path"
        private const val STATE_EXPORT_IN_FLIGHT = "wolf_shell_export_in_flight"
        private const val STATE_IMPORT_IN_FLIGHT = "wolf_shell_import_in_flight"
        private const val STATE_INSTANCE_STAGING_TOKEN = "wolf_shell_instance_staging_token"
        private const val STATE_OWNED_STAGING_PATHS = "wolf_shell_owned_staging_paths"
        private val STALE_SAF_STAGING_NAMES = arrayOf(
            SAF_IMPORT_STAGING_NAME,
            SAF_IMPORT_STAGING_PART_NAME,
            SAF_EXPORT_STAGING_NAME,
            "saf_export_pending.tmp.tmp",
            "saf_export_pending.tmp.swap.tmp",
            "saf_export_pending.zip.tmp",
            ".saf_export_pending.zip",
            ".saf_export_pending.zip.tmp",
            ".saf_import_pending.zip",
            ".saf_import_pending.sav"
        )

        init {
            System.loadLibrary("wolf_shell")
        }

        // Names crossing JNI must be single-segment names without traversal or control chars.
        @JvmStatic
        @JvmName("sanitizeImportDisplayName")
        internal fun sanitizeImportDisplayName(raw: String?): String {
            if (raw.isNullOrEmpty()) return DEFAULT_IMPORT_DISPLAY_NAME
            val separatorsReplaced = raw.replace('/', '_').replace('\\', '_')
            val filtered = buildString(separatorsReplaced.length) {
                for (ch in separatorsReplaced) {
                    if (ch.code >= 0x20 && ch.code != 0x7F) append(ch)
                }
            }
            var withoutTraversal = filtered
            while (withoutTraversal.contains("..")) {
                withoutTraversal = withoutTraversal.replace("..", "")
            }
            val trimmed = withoutTraversal.trim()
            if (trimmed.isEmpty() || trimmed == ".") return DEFAULT_IMPORT_DISPLAY_NAME
            if (trimmed.length <= MAX_IMPORT_DISPLAY_NAME_CHARS) return trimmed

            val dotIndex = trimmed.lastIndexOf('.')
            val extension = if (
                dotIndex > 0 &&
                trimmed.length - dotIndex <= MAX_IMPORT_EXTENSION_CHARS
            ) {
                trimmed.substring(dotIndex)
            } else {
                ""
            }
            val prefixLength = MAX_IMPORT_DISPLAY_NAME_CHARS - extension.length
            val prefix = trimmed.substring(0, prefixLength).trimEnd('.')
            val truncated = prefix + extension
            if (truncated.isBlank() || truncated == ".") return DEFAULT_IMPORT_DISPLAY_NAME
            return truncated
        }
    }

    private class SafFileTooLargeException : Exception("file_too_large")

    @Volatile
    private var safeInsetsPx: IntArray = intArrayOf(0, 0, 0, 0)

    private var audioManager: AudioManager? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var noisyReceiverRegistered: Boolean = false
    private var displayManager: DisplayManager? = null
    private var displayListenerRegistered: Boolean = false

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit

        override fun onDisplayRemoved(displayId: Int) = Unit

        override fun onDisplayChanged(displayId: Int) {
            reportSupportedRefreshRates()
        }
    }

    // Single-threaded background executor keeps streaming ContentResolver SAF I/O
    // off the UI thread and serializes staged file reads/writes/deletes.
    private val safIoExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "ImoutoSafIo").apply { isDaemon = true }
    }
    private val importInFlight = AtomicBoolean(false)
    private val exportLock = Any()
    private var exportInFlight: Boolean = false
    private var pendingExportFilePath: String? = null
    @Volatile
    private var instanceStagingToken: String = ""
    private val ownedStagingPathsLock = Any()
    private val ownedStagingPaths = LinkedHashSet<String>()

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS,
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                notifyAudioPaused(paused = true, ducked = false)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                notifyAudioPaused(paused = false, ducked = true)
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                notifyAudioPaused(paused = false, ducked = false)
            }
        }
    }

    private val becomingNoisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                notifyAudioBecomingNoisy()
            }
        }
    }

    // Activity Result launchers must be registered before STARTED.
    private val openSaveDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
            handleImportDocumentResult(uri)
        }

    private val createSaveDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.CreateDocument("application/zip")) { uri: Uri? ->
            handleExportDocumentResult(uri)
        }

    private val createSavDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri: Uri? ->
            handleExportDocumentResult(uri)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        if (savedInstanceState != null) {
            instanceStagingToken = savedInstanceState
                .getString(STATE_INSTANCE_STAGING_TOKEN)
                ?.takeIf { it.isNotBlank() }
                ?: UUID.randomUUID().toString()
            val restoredExportPath = savedInstanceState
                .getString(STATE_PENDING_EXPORT_PATH)
                ?.takeIf { it.isNotBlank() }
            val restoredExportInFlight = savedInstanceState.getBoolean(
                STATE_EXPORT_IN_FLIGHT,
                restoredExportPath != null
            )
            synchronized(exportLock) {
                pendingExportFilePath = restoredExportPath
                exportInFlight = restoredExportInFlight && restoredExportPath != null
            }
            importInFlight.set(savedInstanceState.getBoolean(STATE_IMPORT_IN_FLIGHT, false))
            val restoredOwned = savedInstanceState.getStringArrayList(STATE_OWNED_STAGING_PATHS)
            synchronized(ownedStagingPathsLock) {
                if (restoredOwned != null) {
                    ownedStagingPaths.addAll(restoredOwned.filter { it.isNotBlank() })
                }
                if (restoredExportPath != null) {
                    ownedStagingPaths.add(restoredExportPath)
                }
            }
        } else {
            instanceStagingToken = UUID.randomUUID().toString()
            // Sweep residual SAF staging temps only on cold start before GameActivity enters
            // android_main so recreated instances retain in-flight SAF picker files.
            sweepStaleSafStagingFiles()
        }
        configureEdgeToEdge()
        super.onCreate(savedInstanceState)

        audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        installWindowInsetsObserver()
        applyImmersiveSystemBars()
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    notifyBackPressed()
                }
            }
        )
        reportSupportedRefreshRates()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_INSTANCE_STAGING_TOKEN, instanceStagingToken)
        val (exportPath, inFlight) = synchronized(exportLock) {
            pendingExportFilePath to exportInFlight
        }
        if (exportPath != null) {
            outState.putString(STATE_PENDING_EXPORT_PATH, exportPath)
        }
        outState.putBoolean(STATE_EXPORT_IN_FLIGHT, inFlight)
        outState.putBoolean(STATE_IMPORT_IN_FLIGHT, importInFlight.get())
        val ownedSnapshot = synchronized(ownedStagingPathsLock) {
            ArrayList(ownedStagingPaths)
        }
        if (ownedSnapshot.isNotEmpty()) {
            outState.putStringArrayList(STATE_OWNED_STAGING_PATHS, ownedSnapshot)
        }
    }

    override fun onResume() {
        super.onResume()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        applyImmersiveSystemBars()
        notifyActivityLifecycleChanged(paused = false)
        registerNoisyReceiver()
        requestGameAudioFocus()
        registerDisplayListener()
        reportSupportedRefreshRates()
    }

    override fun onPause() {
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        notifyActivityLifecycleChanged(paused = true)
        notifyAudioPaused(paused = true, ducked = false)
        unregisterNoisyReceiver()
        abandonGameAudioFocus()
        unregisterDisplayListener()
        super.onPause()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) {
            notifyTrimMemory(level)
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onLowMemory() {
        super.onLowMemory()
        notifyTrimMemory(ComponentCallbacks2.TRIM_MEMORY_COMPLETE)
    }

    override fun onDestroy() {
        // Only clean up staging files belonging to this instance when the activity is truly
        // finishing; configuration changes and system recreation ("Don't keep activities")
        // hand pending SAF picker state to the recreated instance via onSaveInstanceState.
        if (isFinishing) {
            val pendingExportPath = synchronized(exportLock) {
                val path = pendingExportFilePath
                pendingExportFilePath = null
                exportInFlight = false
                path
            }
            val ownedPaths = drainOwnedStagingPaths()
            val token = instanceStagingToken
            val cleanupTask = Runnable {
                pendingExportPath?.let { deleteFileQuietly(File(it)) }
                for (path in ownedPaths) {
                    deleteFileQuietly(File(path))
                }
                cleanupOwnedStagingFilesByToken(token)
            }
            try {
                safIoExecutor.execute(cleanupTask)
            } catch (_: Exception) {
                cleanupTask.run()
            }
        }
        unregisterNoisyReceiver()
        abandonGameAudioFocus()
        unregisterDisplayListener()
        safIoExecutor.shutdown()
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyImmersiveSystemBars()
        }
    }

    // -------------------------------------------------------------------------
    // JNI-callable helpers invoked by Rust (`wolf_shell`)
    // -------------------------------------------------------------------------

    /** Returns `[left, top, right, bottom]` safe-area insets in physical pixels. */
    fun getSafeAreaInsetsPx(): IntArray = safeInsetsPx.copyOf()

    /** Returns `Context.getFilesDir()` path aligned with `v0.1.5` Godot `user://`. */
    fun getFilesDirPath(): String = filesDir.absolutePath

    /** Launches the SAF document picker for importing a `.zip` or `.sav` archive. */
    fun launchImportSavePicker(mimeTypes: Array<String>?) {
        if (!importInFlight.compareAndSet(false, true)) {
            Log.w(TAG, "SAF import already in progress; ignoring duplicate request")
            return
        }
        val types = if (mimeTypes.isNullOrEmpty()) {
            arrayOf("application/zip", "application/octet-stream", "*/*")
        } else {
            mimeTypes.copyOf()
        }
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                importInFlight.set(false)
                notifySafImportResult("", null, "activity_destroyed")
                return@runOnUiThread
            }
            try {
                openSaveDocumentLauncher.launch(types)
            } catch (e: Exception) {
                importInFlight.set(false)
                Log.w(TAG, "Failed to launch SAF import picker", e)
                notifySafImportResult("", null, "picker_launch_failed: ${e.message}")
            }
        }
    }

    /**
     * Launches the SAF document creator for exporting a staged `.zip` or `.sav` file.
     *
     * JNI signature: `(Ljava/lang/String;Ljava/lang/String;)V`.
     */
    fun launchExportSavePicker(suggestedName: String, stagedFilePath: String) {
        val name = suggestedName.ifBlank { "ImoutoLife-saves.zip" }
        if (stagedFilePath.isBlank()) {
            notifySafExportResult(false, "missing_export_file")
            return
        }
        val effectivePath: String
        var supersededPath: String? = null
        synchronized(exportLock) {
            if (exportInFlight) {
                Log.w(TAG, "SAF export already in progress; ignoring duplicate request")
                if (pendingExportFilePath != stagedFilePath) {
                    deleteFileAsync(stagedFilePath)
                }
                return
            }
            effectivePath = try {
                claimInstanceUniqueExportPath(stagedFilePath)
            } catch (e: Exception) {
                Log.w(TAG, "Rejected invalid SAF export staging path", e)
                notifySafExportResult(false, "invalid_export_path")
                return
            }
            if (pendingExportFilePath != null && pendingExportFilePath != effectivePath) {
                supersededPath = pendingExportFilePath
            }
            exportInFlight = true
            pendingExportFilePath = effectivePath
        }
        trackOwnedStagingPath(effectivePath)
        supersededPath?.let {
            untrackOwnedStagingPath(it)
            deleteFileAsync(it)
        }

        val isSavExport = name.lowercase().endsWith(".sav")
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                finishPendingExportWithError("activity_destroyed")
                return@runOnUiThread
            }
            try {
                if (isSavExport) {
                    createSavDocumentLauncher.launch(name)
                } else {
                    createSaveDocumentLauncher.launch(name)
                }
            } catch (e: Exception) {
                Log.w(TAG, "Failed to launch SAF export picker", e)
                finishPendingExportWithError("picker_launch_failed: ${e.message}")
            }
        }
    }

    /**
     * Applies a target presentation frame rate in Hz on the UI thread via
     * `Surface.setFrameRate` (API 30+) and `preferredDisplayModeId` (API 23+).
     *
     * JNI signature: `(F)V`.
     */
    fun applyTargetFrameRate(fps: Float) {
        if (!fps.isFinite() || fps <= 0f) {
            Log.w(TAG, "Ignoring invalid target frame rate: $fps")
            return
        }
        runOnUiThread {
            applySurfaceFrameRate(fps)
            applyPreferredDisplayMode(fps)
        }
    }

    // -------------------------------------------------------------------------
    // Display refresh rates
    // -------------------------------------------------------------------------

    @Suppress("DEPRECATION")
    private fun currentDisplay(): Display? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display
        } else {
            windowManager.defaultDisplay
        }
    }

    @Suppress("DEPRECATION")
    private fun querySupportedRefreshRates(): FloatArray {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return FloatArray(0)
        return try {
            val activeDisplay = currentDisplay() ?: return FloatArray(0)
            val currentMode = activeDisplay.mode
            activeDisplay.supportedModes
                .filter { mode ->
                    mode.physicalWidth == currentMode.physicalWidth &&
                        mode.physicalHeight == currentMode.physicalHeight
                }
                .map { it.refreshRate }
                .filter { it.isFinite() && it > 0f }
                .distinct()
                .sorted()
                .toFloatArray()
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to read display supportedModes", t)
            FloatArray(0)
        }
    }

    private fun reportSupportedRefreshRates() {
        notifySupportedRefreshRates(querySupportedRefreshRates())
    }

    private fun registerDisplayListener() {
        if (displayListenerRegistered) return
        try {
            val manager = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
            manager.registerDisplayListener(displayListener, null)
            displayManager = manager
            displayListenerRegistered = true
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to register DisplayListener", t)
        }
    }

    private fun unregisterDisplayListener() {
        if (!displayListenerRegistered) return
        try {
            displayManager?.unregisterDisplayListener(displayListener)
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to unregister DisplayListener", t)
        }
        displayListenerRegistered = false
        displayManager = null
    }

    private fun applySurfaceFrameRate(fps: Float) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        try {
            val surfaceView = findSurfaceView(window.decorView)
            val surface = surfaceView?.holder?.surface
            if (surface == null || !surface.isValid) {
                Log.w(TAG, "Surface is not valid yet; skipping Surface.setFrameRate($fps)")
                return
            }
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    surface.setFrameRate(
                        fps,
                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                        Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
                    )
                } else {
                    surface.setFrameRate(fps, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
                }
            } catch (t: Throwable) {
                Log.w(TAG, "Surface.setFrameRate failed for fps=$fps", t)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to locate SurfaceView for fps=$fps", t)
        }
    }

    @Suppress("DEPRECATION")
    private fun applyPreferredDisplayMode(fps: Float) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return
        try {
            val activeDisplay = currentDisplay() ?: return
            val currentMode = activeDisplay.mode
            val matched = activeDisplay.supportedModes
                .filter { mode ->
                    mode.physicalWidth == currentMode.physicalWidth &&
                        mode.physicalHeight == currentMode.physicalHeight &&
                        abs(mode.refreshRate - fps) <= 1.5f
                }
                .minByOrNull { abs(it.refreshRate - fps) }
            if (matched == null) {
                Log.w(
                    TAG,
                    "No display mode within 1.5 Hz of fps=$fps at ${currentMode.physicalWidth}x${currentMode.physicalHeight}"
                )
                return
            }
            val attrs = window.attributes
            attrs.preferredDisplayModeId = matched.modeId
            window.attributes = attrs
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to apply preferredDisplayModeId for fps=$fps", t)
        }
    }

    private fun findSurfaceView(root: View?): SurfaceView? {
        if (root == null) return null
        if (root is SurfaceView) return root
        if (root is ViewGroup) {
            for (index in 0 until root.childCount) {
                val found = findSurfaceView(root.getChildAt(index))
                if (found != null) return found
            }
        }
        return null
    }

    // -------------------------------------------------------------------------
    // Window insets & immersive bars
    // -------------------------------------------------------------------------

    private fun configureEdgeToEdge() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
    }

    private fun applyImmersiveSystemBars() {
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun installWindowInsetsObserver() {
        ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
            val safe = insets.getInsets(
                WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.systemBars()
            )
            safeInsetsPx = intArrayOf(safe.left, safe.top, safe.right, safe.bottom)
            notifySafeAreaChanged(safe.left, safe.top, safe.right, safe.bottom)
            ViewCompat.onApplyWindowInsets(view, insets)
        }
        ViewCompat.requestApplyInsets(window.decorView)
    }

    // -------------------------------------------------------------------------
    // Audio focus & becoming noisy
    // -------------------------------------------------------------------------

    private fun requestGameAudioFocus() {
        val manager = audioManager
        if (manager == null) {
            notifyAudioPaused(paused = false, ducked = false)
            return
        }
        abandonGameAudioFocus()
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_GAME)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attrs)
            .setAcceptsDelayedFocusGain(true)
            .setOnAudioFocusChangeListener(audioFocusListener)
            .build()
        audioFocusRequest = request
        when (manager.requestAudioFocus(request)) {
            AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> {
                notifyAudioPaused(paused = false, ducked = false)
            }
            AudioManager.AUDIOFOCUS_REQUEST_DELAYED,
            AudioManager.AUDIOFOCUS_REQUEST_FAILED -> {
                notifyAudioPaused(paused = true, ducked = false)
            }
            else -> {
                notifyAudioPaused(paused = true, ducked = false)
            }
        }
    }

    private fun abandonGameAudioFocus() {
        val manager = audioManager ?: return
        val request = audioFocusRequest ?: return
        manager.abandonAudioFocusRequest(request)
        audioFocusRequest = null
    }

    private fun registerNoisyReceiver() {
        if (noisyReceiverRegistered) return
        val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        ContextCompat.registerReceiver(
            this,
            becomingNoisyReceiver,
            filter,
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        noisyReceiverRegistered = true
    }

    private fun unregisterNoisyReceiver() {
        if (!noisyReceiverRegistered) return
        try {
            unregisterReceiver(becomingNoisyReceiver)
        } catch (_: IllegalArgumentException) {
            // Receiver was already unregistered by the system.
        }
        noisyReceiverRegistered = false
    }

    // -------------------------------------------------------------------------
    // SAF document I/O
    // -------------------------------------------------------------------------

    private fun handleImportDocumentResult(uri: Uri?) {
        if (uri == null) {
            importInFlight.set(false)
            notifySafImportResult("", null, "cancelled")
            return
        }
        try {
            safIoExecutor.execute {
                var displayName = "imported.sav"
                try {
                    displayName = queryDisplayName(uri)
                    val stagedFile = streamUriToStagingFile(uri)
                    // Untrack before JNI delivery so onDestroy cannot delete a file owned by native.
                    untrackOwnedStagingPath(stagedFile.absolutePath)
                    notifySafImportResult(displayName, stagedFile.absolutePath, null)
                } catch (_: SafFileTooLargeException) {
                    notifySafImportResult(displayName, null, "file_too_large")
                } catch (e: Exception) {
                    Log.w(TAG, "Failed to stream imported SAF document", e)
                    notifySafImportResult(displayName, null, e.message ?: "read_failed")
                } finally {
                    importInFlight.set(false)
                }
            }
        } catch (e: Exception) {
            importInFlight.set(false)
            Log.w(TAG, "Failed to schedule SAF import stream", e)
            notifySafImportResult("", null, e.message ?: "read_failed")
        }
    }

    private fun handleExportDocumentResult(uri: Uri?) {
        if (uri == null) {
            finishPendingExportWithError("cancelled")
            return
        }
        try {
            safIoExecutor.execute {
                val stagedPath = synchronized(exportLock) { pendingExportFilePath }
                val stagedFile = stagedPath?.let { canonicalFileInsideFilesDir(File(it)) }
                try {
                    if (stagedFile == null || !stagedFile.isFile) {
                        notifySafExportResult(false, "missing_export_file")
                        return@execute
                    }
                    if (stagedFile.length() > MAX_SAF_TRANSFER_BYTES) {
                        notifySafExportResult(false, "file_too_large")
                        return@execute
                    }
                    val outStream = try {
                        contentResolver.openOutputStream(uri, "wt")
                    } catch (e: Exception) {
                        Log.w(TAG, "openOutputStream(\"wt\") failed; falling back to \"w\"", e)
                        contentResolver.openOutputStream(uri, "w")
                    } ?: throw IllegalStateException("content resolver returned null output stream")
                    FileInputStream(stagedFile).use { input ->
                        outStream.use { out ->
                            val buf = ByteArray(SAF_IO_BUFFER_BYTES)
                            var total = 0L
                            while (true) {
                                val n = input.read(buf)
                                if (n == -1) break
                                if (n == 0) continue
                                if (n.toLong() > MAX_SAF_TRANSFER_BYTES - total) {
                                    throw SafFileTooLargeException()
                                }
                                out.write(buf, 0, n)
                                total += n.toLong()
                            }
                            out.flush()
                        }
                    }
                    notifySafExportResult(true, null)
                } catch (_: SafFileTooLargeException) {
                    notifySafExportResult(false, "file_too_large")
                } catch (e: Exception) {
                    Log.w(TAG, "Failed to stream exported SAF document", e)
                    notifySafExportResult(false, e.message ?: "write_failed")
                } finally {
                    deleteFileQuietly(stagedFile)
                    untrackOwnedStagingPath(stagedPath)
                    synchronized(exportLock) {
                        if (pendingExportFilePath == stagedPath) {
                            pendingExportFilePath = null
                        }
                        exportInFlight = false
                    }
                }
            }
        } catch (e: Exception) {
            val stagedPath = synchronized(exportLock) {
                val path = pendingExportFilePath
                pendingExportFilePath = null
                exportInFlight = false
                path
            }
            stagedPath?.let { deleteFileQuietly(File(it)) }
            untrackOwnedStagingPath(stagedPath)
            Log.w(TAG, "Failed to schedule SAF export stream", e)
            notifySafExportResult(false, e.message ?: "write_failed")
        }
    }

    private fun finishPendingExportWithError(error: String) {
        val cleanupAndNotify = Runnable {
            val stagedPath = synchronized(exportLock) { pendingExportFilePath }
            try {
                stagedPath?.let { deleteFileQuietly(File(it)) }
                untrackOwnedStagingPath(stagedPath)
            } finally {
                synchronized(exportLock) {
                    if (pendingExportFilePath == stagedPath) {
                        pendingExportFilePath = null
                    }
                    exportInFlight = false
                }
            }
            notifySafExportResult(false, error)
        }
        try {
            safIoExecutor.execute(cleanupAndNotify)
        } catch (_: Exception) {
            cleanupAndNotify.run()
        }
    }

    private fun trackOwnedStagingPath(path: String) {
        if (path.isBlank()) return
        synchronized(ownedStagingPathsLock) {
            ownedStagingPaths.add(path)
        }
    }

    private fun untrackOwnedStagingPath(path: String?) {
        if (path.isNullOrBlank()) return
        synchronized(ownedStagingPathsLock) {
            ownedStagingPaths.remove(path)
        }
    }

    private fun drainOwnedStagingPaths(): List<String> {
        synchronized(ownedStagingPathsLock) {
            val snapshot = ownedStagingPaths.toList()
            ownedStagingPaths.clear()
            return snapshot
        }
    }

    private fun isOwnedStagingFileName(name: String, token: String): Boolean {
        if (token.isBlank()) return false
        return name.startsWith("${SAF_IMPORT_STAGING_PREFIX}${token}_") ||
            name.startsWith("${SAF_EXPORT_STAGING_PREFIX}${token}_")
    }

    private fun cleanupOwnedStagingFilesByToken(token: String) {
        if (token.isBlank()) return
        try {
            val dir = filesDir ?: return
            val children = dir.listFiles() ?: return
            for (child in children) {
                if (child.isFile && isOwnedStagingFileName(child.name, token)) {
                    deleteFileQuietly(child)
                }
            }
        } catch (_: Exception) {
            // Best-effort cleanup only.
        }
    }

    private fun ensureInstanceStagingToken(): String {
        val current = instanceStagingToken
        if (current.isNotBlank()) return current
        return synchronized(ownedStagingPathsLock) {
            instanceStagingToken.ifBlank {
                UUID.randomUUID().toString().also { instanceStagingToken = it }
            }
        }
    }

    private fun claimInstanceUniqueExportPath(stagedFilePath: String): String {
        if (stagedFilePath.isBlank()) {
            throw IllegalArgumentException("staged export path is blank")
        }
        val baseDir = filesDir?.canonicalFile
            ?: throw SecurityException("filesDir is unavailable")
        val rawFile = File(stagedFilePath)
        if (Files.isSymbolicLink(rawFile.toPath())) {
            throw SecurityException("staged export path must not be a symbolic link")
        }
        val canonicalSrc = canonicalFileInsideFilesDir(rawFile)
            ?: throw SecurityException("staged export path is outside filesDir")
        if (canonicalSrc.isDirectory) {
            throw IllegalArgumentException("staged export path is a directory")
        }
        if (!canonicalSrc.isFile) return canonicalSrc.absolutePath
        val token = ensureInstanceStagingToken()
        val unique = File(baseDir, "${SAF_EXPORT_STAGING_PREFIX}${token}_${UUID.randomUUID()}.tmp")
        return try {
            if (canonicalSrc.renameTo(unique)) {
                unique.absolutePath
            } else {
                canonicalSrc.absolutePath
            }
        } catch (_: Exception) {
            canonicalSrc.absolutePath
        }
    }

    private fun canonicalFileInsideFilesDir(file: File?): File? {
        if (file == null) return null
        return try {
            val dir = filesDir ?: return null
            val base = dir.canonicalFile
            val candidate = file.canonicalFile
            if (candidate == base) return null
            if (!candidate.toPath().startsWith(base.toPath())) return null
            candidate
        } catch (_: Exception) {
            null
        }
    }

    private fun deleteFileAsync(path: String) {
        try {
            safIoExecutor.execute { deleteFileQuietly(File(path)) }
        } catch (_: Exception) {
            deleteFileQuietly(File(path))
        }
    }

    private fun deleteFileQuietly(file: File?) {
        if (file == null || Files.isSymbolicLink(file.toPath())) return
        if (canonicalFileInsideFilesDir(file) == null) return
        try {
            if (file.isFile) {
                file.delete()
            }
        } catch (_: Exception) {
            // Best-effort cleanup only.
        }
    }

    private fun sweepStaleSafStagingFiles() {
        try {
            val dir = filesDir ?: return
            for (name in STALE_SAF_STAGING_NAMES) {
                deleteFileQuietly(File(dir, name))
            }
            val token = instanceStagingToken
            val children = dir.listFiles() ?: return
            for (child in children) {
                if (!child.isFile) continue
                val name = child.name
                val isTokenizedStaging =
                    name.startsWith(SAF_IMPORT_STAGING_PREFIX) ||
                        name.startsWith(SAF_EXPORT_STAGING_PREFIX)
                if (isTokenizedStaging && !isOwnedStagingFileName(name, token)) {
                    deleteFileQuietly(child)
                }
            }
        } catch (_: Exception) {
            // Best-effort startup sweep only.
        }
    }

    private fun queryDisplayName(uri: Uri): String {
        val raw = try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        if (idx >= 0) cursor.getString(idx) else null
                    } else {
                        null
                    }
                }
        } catch (_: Exception) {
            null
        }
        return sanitizeImportDisplayName(raw)
    }

    private fun streamUriToStagingFile(uri: Uri): File {
        val token = ensureInstanceStagingToken()
        val opId = UUID.randomUUID().toString()
        val partFile = File(filesDir, "${SAF_IMPORT_STAGING_PREFIX}${token}_${opId}.tmp.part")
        val dstFile = File(filesDir, "${SAF_IMPORT_STAGING_PREFIX}${token}_${opId}.tmp")
        deleteFileQuietly(partFile)
        deleteFileQuietly(dstFile)
        trackOwnedStagingPath(partFile.absolutePath)
        trackOwnedStagingPath(dstFile.absolutePath)

        val inStream = contentResolver.openInputStream(uri)
            ?: throw IllegalStateException("content resolver returned null input stream")
        try {
            inStream.use { input ->
                FileOutputStream(partFile).use { out ->
                    val buf = ByteArray(SAF_IO_BUFFER_BYTES)
                    var total = 0L
                    while (true) {
                        val n = input.read(buf)
                        if (n == -1) break
                        if (n == 0) continue
                        if (n.toLong() > MAX_SAF_TRANSFER_BYTES - total) {
                            throw SafFileTooLargeException()
                        }
                        out.write(buf, 0, n)
                        total += n.toLong()
                    }
                    out.flush()
                }
            }
            if (dstFile.exists()) {
                val canonicalDst = canonicalFileInsideFilesDir(dstFile)
                if (canonicalDst == null || !canonicalDst.delete()) {
                    throw IllegalStateException("failed to replace existing SAF import staging file")
                }
            }
            if (!partFile.renameTo(dstFile)) {
                throw IllegalStateException("failed to finalize SAF import staging file")
            }
            untrackOwnedStagingPath(partFile.absolutePath)
            return dstFile
        } catch (e: Exception) {
            deleteFileQuietly(partFile)
            deleteFileQuietly(dstFile)
            untrackOwnedStagingPath(partFile.absolutePath)
            untrackOwnedStagingPath(dstFile.absolutePath)
            throw e
        }
    }

    // -------------------------------------------------------------------------
    // Native JNI callback hooks (implemented by `wolf_shell` on Android)
    // -------------------------------------------------------------------------

    private fun notifySafeAreaChanged(left: Int, top: Int, right: Int, bottom: Int) {
        try {
            nativeOnSafeAreaChanged(left, top, right, bottom)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnSafeAreaChanged failed", t)
        }
    }

    private fun notifyAudioPaused(paused: Boolean, ducked: Boolean) {
        try {
            nativeOnAudioFocusChanged(paused, ducked)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnAudioFocusChanged failed", t)
        }
    }

    private fun notifyActivityLifecycleChanged(paused: Boolean) {
        try {
            nativeOnActivityLifecycleChanged(paused)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnActivityLifecycleChanged failed", t)
        }
    }

    private fun notifyAudioBecomingNoisy() {
        try {
            nativeOnAudioBecomingNoisy()
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnAudioBecomingNoisy failed", t)
        }
    }

    private fun notifySafImportResult(displayName: String, stagedPath: String?, error: String?) {
        try {
            nativeOnSafImportResult(sanitizeImportDisplayName(displayName), stagedPath, error)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnSafImportResult failed", t)
        }
    }

    private fun notifySafExportResult(success: Boolean, error: String?) {
        try {
            nativeOnSafExportResult(success, error)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnSafExportResult failed", t)
        }
    }

    private fun notifyBackPressed() {
        try {
            nativeOnBackPressed()
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnBackPressed failed", t)
        }
    }

    private fun notifyTrimMemory(level: Int) {
        try {
            nativeOnTrimMemory(level)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeOnTrimMemory failed", t)
        }
    }

    private fun notifySupportedRefreshRates(rates: FloatArray) {
        try {
            nativeNotifySupportedRefreshRates(rates)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        } catch (t: Throwable) {
            Log.e(TAG, "JNI callback nativeNotifySupportedRefreshRates failed", t)
        }
    }

    private external fun nativeOnSafeAreaChanged(left: Int, top: Int, right: Int, bottom: Int)
    private external fun nativeOnAudioFocusChanged(paused: Boolean, ducked: Boolean)
    private external fun nativeOnActivityLifecycleChanged(paused: Boolean)
    private external fun nativeOnAudioBecomingNoisy()
    private external fun nativeOnSafImportResult(
        displayName: String,
        stagedPath: String?,
        error: String?
    )
    private external fun nativeOnSafExportResult(success: Boolean, error: String?)
    private external fun nativeOnBackPressed()
    private external fun nativeOnTrimMemory(level: Int)
    private external fun nativeNotifySupportedRefreshRates(rates: FloatArray)
}
