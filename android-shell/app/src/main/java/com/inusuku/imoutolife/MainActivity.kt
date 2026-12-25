package com.inusuku.imoutolife

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.view.WindowManager
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import java.io.ByteArrayOutputStream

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
 */
class MainActivity : GameActivity() {

    companion object {
        private const val TAG = "ImoutoLifeShell"
        // Hard cap on imported SAF save payloads (64 MiB) to bound memory use.
        private const val MAX_IMPORT_BYTES = 64 * 1024 * 1024

        init {
            System.loadLibrary("wolf_shell")
        }
    }

    @Volatile
    private var safeInsetsPx: IntArray = intArrayOf(0, 0, 0, 0)

    private var audioManager: AudioManager? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var noisyReceiverRegistered: Boolean = false

    @Volatile
    private var pendingExportBytes: ByteArray? = null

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
                notifyAudioPaused(paused = true, ducked = false)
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

    override fun onCreate(savedInstanceState: Bundle?) {
        configureEdgeToEdge()
        super.onCreate(savedInstanceState)

        audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        installWindowInsetsObserver()
        applyImmersiveSystemBars()
    }

    override fun onResume() {
        super.onResume()
        applyImmersiveSystemBars()
        registerNoisyReceiver()
        requestGameAudioFocus()
    }

    override fun onPause() {
        unregisterNoisyReceiver()
        abandonGameAudioFocus()
        super.onPause()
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
        val types = if (mimeTypes.isNullOrEmpty()) {
            arrayOf("application/zip", "application/octet-stream", "*/*")
        } else {
            mimeTypes
        }
        runOnUiThread {
            try {
                openSaveDocumentLauncher.launch(types)
            } catch (e: Exception) {
                Log.w(TAG, "Failed to launch SAF import picker", e)
                notifySafImportResult("", null, "picker_launch_failed: ${e.message}")
            }
        }
    }

    /** Launches the SAF document creator for exporting a `.zip` or `.sav` payload. */
    fun launchExportSavePicker(suggestedName: String, payload: ByteArray) {
        pendingExportBytes = payload
        val name = suggestedName.ifBlank { "ImoutoLife-saves.zip" }
        runOnUiThread {
            try {
                createSaveDocumentLauncher.launch(name)
            } catch (e: Exception) {
                pendingExportBytes = null
                Log.w(TAG, "Failed to launch SAF export picker", e)
                notifySafExportResult(false, "picker_launch_failed: ${e.message}")
            }
        }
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
        val manager = audioManager ?: return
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
        val result = manager.requestAudioFocus(request)
        if (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            notifyAudioPaused(paused = false, ducked = false)
        } else if (result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
            notifyAudioPaused(paused = true, ducked = false)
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
            notifySafImportResult("", null, "cancelled")
            return
        }
        val displayName = queryDisplayName(uri) ?: "imported.sav"
        try {
            val bytes = readUriBounded(uri, MAX_IMPORT_BYTES)
            notifySafImportResult(displayName, bytes, null)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to read imported SAF document", e)
            notifySafImportResult(displayName, null, e.message ?: "read_failed")
        }
    }

    private fun handleExportDocumentResult(uri: Uri?) {
        val payload = pendingExportBytes
        pendingExportBytes = null
        if (uri == null) {
            notifySafExportResult(false, "cancelled")
            return
        }
        if (payload == null) {
            notifySafExportResult(false, "missing_export_payload")
            return
        }
        try {
            val stream = contentResolver.openOutputStream(uri, "wt")
                ?: throw IllegalStateException("content resolver returned null output stream")
            stream.use { out ->
                out.write(payload)
                out.flush()
            }
            notifySafExportResult(true, null)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to write exported SAF document", e)
            notifySafExportResult(false, e.message ?: "write_failed")
        }
    }

    private fun queryDisplayName(uri: Uri): String? {
        return try {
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
    }

    private fun readUriBounded(uri: Uri, maxBytes: Int): ByteArray {
        val stream = contentResolver.openInputStream(uri)
            ?: throw IllegalStateException("content resolver returned null input stream")
        return stream.use { input ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(16 * 1024)
            var total = 0
            while (true) {
                val read = input.read(buf)
                if (read <= 0) break
                total += read
                if (total > maxBytes) {
                    throw IllegalStateException("imported file exceeds $maxBytes byte limit")
                }
                out.write(buf, 0, read)
            }
            out.toByteArray()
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
        }
    }

    private fun notifyAudioPaused(paused: Boolean, ducked: Boolean) {
        try {
            nativeOnAudioFocusChanged(paused, ducked)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        }
    }

    private fun notifySafImportResult(displayName: String, payload: ByteArray?, error: String?) {
        try {
            nativeOnSafImportResult(displayName, payload, error)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        }
    }

    private fun notifySafExportResult(success: Boolean, error: String?) {
        try {
            nativeOnSafExportResult(success, error)
        } catch (_: UnsatisfiedLinkError) {
            // Native hook not linked yet during early skeleton bring-up.
        }
    }

    private external fun nativeOnSafeAreaChanged(left: Int, top: Int, right: Int, bottom: Int)
    private external fun nativeOnAudioFocusChanged(paused: Boolean, ducked: Boolean)
    private external fun nativeOnSafImportResult(
        displayName: String,
        payload: ByteArray?,
        error: String?
    )
    private external fun nativeOnSafExportResult(success: Boolean, error: String?)
}
