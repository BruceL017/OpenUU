package ren.onekb.openuu

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.MediaStore
import android.util.Base64
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * Foreground service hosting OpenUU's Dual-Mode Android Controlled Host (`Host`) pipeline:
 *
 * 1. **Basic Full-Screen Mode ([AndroidHostMode.BASIC_FULLSCREEN])**:
 *    - Zero ADB/Root setup: uses `MediaProjection` (locked to Entire Screen on Android 14/15) +
 *      `AccessibilityService` touch/IME injection, exposing only `__openuu_full_desktop__`.
 * 2. **Enhanced Multi-Window Mode ([AndroidHostMode.ENHANCED_MULTI_WINDOW])**:
 *    - Built-in `OpenUUPrivServer` (`UID 2000` Wireless Debugging or `UID 0` Root):
 *    - No `MediaProjection` popup and no `AccessibilityService` required;
 *    - Creates independent `VirtualDisplay` + H.264 encoder per opened app so remote clients can run
 *      multiple Android apps concurrently in separate windows, including Dual-App WeChat (`@0` & `@999`)
 *      without triggering OEM "开哪个" chooser sheets.
 */
class AndroidHostService : Service(), NativeCallbackListener {

    companion object {
        private const val TAG = "OpenUUHostSvc"
        private const val CHANNEL_ID = "openuu_android_host_channel"
        private const val NOTIF_ID = 39482

        const val ACTION_START_HOST = "ren.onekb.openuu.action.START_HOST"
        const val ACTION_STOP_HOST = "ren.onekb.openuu.action.STOP_HOST"
        const val ACTION_DISCONNECT_CLIENT = "ren.onekb.openuu.action.DISCONNECT_CLIENT"
        const val ACTION_REFRESH_PIN = "ren.onekb.openuu.action.REFRESH_PIN"
        const val ACTION_UPDATE_VIRTUAL_DPI = "ren.onekb.openuu.action.UPDATE_VIRTUAL_DPI"
        const val ACTION_UPDATE_HOST_QUALITY = "ren.onekb.openuu.action.UPDATE_HOST_QUALITY"
        const val ACTION_UPDATE_ALLOW_LAN_SCREEN_OFF = "ren.onekb.openuu.action.UPDATE_ALLOW_LAN_SCREEN_OFF"
        const val ACTION_SET_HOST_SCREEN_OFF = "ren.onekb.openuu.action.SET_HOST_SCREEN_OFF"

        const val EXTRA_HOST_MODE = "extra_host_mode"
        const val EXTRA_RESULT_CODE = "extra_mp_result_code"
        const val EXTRA_RESULT_DATA = "extra_mp_result_data"
        const val EXTRA_PREFERRED_PIN = "extra_preferred_pin"
        const val EXTRA_BIND_PORT = "extra_bind_port"
        const val EXTRA_SYNTHETIC_MODE = "extra_synthetic_mode"
        const val EXTRA_VIRTUAL_BASE_DPI = "extra_virtual_base_dpi"
        const val EXTRA_HOST_QUALITY = "extra_host_quality"
        const val EXTRA_ALLOW_LAN_SCREEN_OFF = "extra_allow_lan_screen_off"
        const val EXTRA_SCREEN_OFF_TARGET = "extra_screen_off_target"

        @Volatile
        private var activeInstance: AndroidHostService? = null

        private val _hostState = MutableStateFlow(LocalHostUiState())
        val hostState: StateFlow<LocalHostUiState> = _hostState.asStateFlow()

        private val _hostLogs = MutableStateFlow<List<String>>(emptyList())
        val hostLogs: StateFlow<List<String>> = _hostLogs.asStateFlow()

        fun refreshLocalizedState() {
            val inst = activeInstance
            if (inst != null) {
                inst.refreshLocalizedUi()
            } else {
                _hostState.update {
                    if (!it.isRunning) {
                        it.copy(
                            coordStatus = L10n.t("hsvc.coord_off"),
                            qualityBadge = L10n.t("quality.auto")
                        )
                    } else {
                        it
                    }
                }
            }
        }

        private fun emitHostLog(msg: String) {
            Log.i(TAG, msg)
            _hostLogs.update { prev -> (prev + L10n.t("hsvc.log_prefix", msg)).takeLast(80) }
        }
    }

    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val mainHandler = Handler(Looper.getMainLooper())

    @Volatile
    private var hostRuntimeHandle: Long = 0L

    @Volatile
    private var activeHostMode: AndroidHostMode = AndroidHostMode.BASIC_FULLSCREEN

    private var mediaProjection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var syntheticMode: Boolean = false

    private val streamLock = Any()
    private var videoEncoder: ScreenCaptureEncoder? = null
    private var audioEncoder: SystemAudioEncoder? = null
    private var privClient: PrivDaemonClient? = null

    @Volatile
    private var activeWindowId: Int = 0
    private var activeWindowTitle: String = ""
    private var activeWindowIconB64: String = ""
    @Volatile
    private var rawCoordStatus: String = ""

    @Volatile
    private var currentEncWidth: Int = 720

    @Volatile
    private var currentEncHeight: Int = 1600

    @Volatile
    private var nominalBasicWidth: Int = 720

    @Volatile
    private var nominalBasicHeight: Int = 1600

    @Volatile
    private var hostQualityPreset: StreamQualityPreset = StreamQualityPreset.AUTO

    @Volatile
    private var clientQuality: ControlEvent.StreamQuality? = null

    private val congestion = HostCongestion()
    private val currentLinkMode get() = congestion.state.linkMode

    @Volatile
    private var currentPhysicalLan: Boolean = false

    @Volatile
    private var allowLanScreenOffPref: Boolean = false

    @Volatile
    private var isScreenOffActive: Boolean = false

    private var cpuWakeLock: PowerManager.WakeLock? = null
    private var screenReceiverRegistered: Boolean = false

    private val physicalPowerKeyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == Intent.ACTION_SCREEN_OFF && isScreenOffActive) {
                setHostPhysicalScreenOff(targetOff = false, reason = "local_power_key")
            }
        }
    }

    @Volatile
    private var currentRttMs: Int = 0

    private data class EffectiveHostStreamParams(
        val maxLongEdge: Int,
        val fps: Int,
        val bitrateBps: Int,
        val preferHevc: Boolean,
        val qualityBadge: String
    )

    private val congestionDecayRunnable = object : Runnable {
        override fun run() {
            if (congestion.decay(SystemClock.elapsedRealtime())) {
                serviceScope.launch(Dispatchers.IO) {
                    applyEffectiveStreamParams("congestion_decay")
                }
            }
            if (congestion.state.level > 0) {
                mainHandler.postDelayed(this, 8_000L)
            }
        }
    }

    @Volatile
    private var clientWantsAudio: Boolean = true

    @Volatile
    private var clientWantsMuteHost: Boolean = false

    private val encodedFrameCounter = AtomicLong(0L)
    private val iconCacheB64 = ConcurrentHashMap<String, String>()
    private var lastSyncedClipboardHash: String = ""
    @Volatile
    private var lastAppsPushedAtMs: Long = 0L

    private var clipboardManager: ClipboardManager? = null
    private val clipboardListener = ClipboardManager.OnPrimaryClipChangedListener {
        if (_hostState.value.connectedClientName.isBlank()) return@OnPrimaryClipChangedListener
        pushHostClipboardToClient()
    }

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit
        override fun onDisplayRemoved(displayId: Int) = Unit
        override fun onDisplayChanged(displayId: Int) {
            if (activeHostMode != AndroidHostMode.BASIC_FULLSCREEN) return
            if (displayId != Display.DEFAULT_DISPLAY) return
            if (activeWindowId == 0) return
            mainHandler.removeCallbacks(recheckOrientationRunnable)
            mainHandler.postDelayed(recheckOrientationRunnable, 180L)
        }
    }

    private val recheckOrientationRunnable = Runnable {
        if (activeHostMode != AndroidHostMode.BASIC_FULLSCREEN || activeWindowId == 0) return@Runnable
        val (physW, physH, _) = queryDisplayMetrics()
        val (newNomW, newNomH) = ScreenCaptureEncoder.computeAlignedEncodeSize(physW, physH, 1920)
        if (newNomW != nominalBasicWidth || newNomH != nominalBasicHeight) {
            nominalBasicWidth = newNomW
            nominalBasicHeight = newNomH
            emitHostLog(L10n.t("hsvc.log_rotated", newNomW, newNomH))
            serviceScope.launch {
                applyEffectiveStreamParams("orientation_changed", forceRestartBasic = true)
            }
        }
    }

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            if (activeHostMode == AndroidHostMode.BASIC_FULLSCREEN) {
                emitHostLog(L10n.t("hsvc.log_proj_ended"))
                stopHostCompletely()
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        L10n.init(applicationContext)
        activeInstance = this
        activeWindowTitle = L10n.t("hsvc.phone_screen")
        ensureNotificationChannel()
        hostQualityPreset = loadSavedHostQualityPref()
        allowLanScreenOffPref = loadAllowLanScreenOffPref()
        _hostState.update { it.copy(allowLanScreenOff = allowLanScreenOffPref) }
        runCatching {
            val filter = IntentFilter(Intent.ACTION_SCREEN_OFF)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(physicalPowerKeyReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                registerReceiver(physicalPowerKeyReceiver, filter)
            }
            screenReceiverRegistered = true
        }
        clipboardManager = runCatching {
            getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        }.getOrNull()
        runCatching {
            clipboardManager?.addPrimaryClipChangedListener(clipboardListener)
        }
        runCatching {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
            dm?.registerDisplayListener(displayListener, mainHandler)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP_HOST -> {
                stopHostCompletely()
                return START_NOT_STICKY
            }
            ACTION_DISCONNECT_CLIENT -> {
                resetStreamQuality()
                val handle = hostRuntimeHandle
                if (handle != 0L) {
                    OpenUUNativeBridge.nativeDisconnect(handle)
                }
                stopActiveMediaStreams()
                _hostState.update {
                    it.copy(
                        connectedClientName = "",
                        linkBadge = "",
                        isPhysicalLanSession = false,
                        isScreenOffActive = false,
                        isStreamingScreen = false,
                        openWindowCount = 0,
                        audioCaptureActive = false
                    )
                }
                updateOngoingNotification()
                return START_STICKY
            }
            ACTION_REFRESH_PIN -> {
                val cur = _hostState.value
                if (cur.isRunning && hostRuntimeHandle != 0L) {
                    val freshPin = OpenUUNativeBridge.nativeGenerateAccessCode(false)
                    saveHostPinPref(freshPin)
                    OpenUUNativeBridge.nativeStopHost(hostRuntimeHandle)
                    resetStreamQuality()
                    val started = OpenUUNativeBridge.nativeStartHost(
                        hostRuntimeHandle,
                        cur.boundPort,
                        freshPin
                    )
                    val parsed = parsePortAndPin(started)
                    if (parsed != null) {
                        _hostState.update {
                            it.copy(
                                boundPort = parsed.first,
                                pin = parsed.second,
                                connectedClientName = "",
                                isStreamingScreen = false,
                                openWindowCount = 0
                            )
                        }
                        emitHostLog(L10n.t("hsvc.log_pin_refreshed"))
                        refreshHostIdentityTicketDelayed()
                        updateOngoingNotification()
                    }
                }
                return START_STICKY
            }
            ACTION_START_HOST -> {
                handleStartHostIntent(intent)
                return START_STICKY
            }
            ACTION_UPDATE_VIRTUAL_DPI -> {
                val baseDpi = intent.getIntExtra(
                    EXTRA_VIRTUAL_BASE_DPI,
                    WirelessAdbActivator.loadVirtualWindowScale(applicationContext).baseDpi
                )
                serviceScope.launch(Dispatchers.IO) {
                    privClient?.setVirtualWindowBaseDpi(baseDpi)
                }
                return START_STICKY
            }
            ACTION_UPDATE_HOST_QUALITY -> {
                val preset = StreamQualityPreset.fromPref(intent.getStringExtra(EXTRA_HOST_QUALITY))
                hostQualityPreset = preset
                saveHostQualityPref(preset)
                serviceScope.launch(Dispatchers.IO) {
                    applyEffectiveStreamParams("host_preset_${preset.prefValue}")
                }
                return START_STICKY
            }
            ACTION_UPDATE_ALLOW_LAN_SCREEN_OFF -> {
                val allowed = intent.getBooleanExtra(EXTRA_ALLOW_LAN_SCREEN_OFF, false)
                allowLanScreenOffPref = allowed
                saveAllowLanScreenOffPref(allowed)
                if (!allowed && isScreenOffActive) {
                    setHostPhysicalScreenOff(targetOff = false, reason = "disabled_on_host")
                } else {
                    _hostState.update { it.copy(allowLanScreenOff = allowed) }
                    pushHostScreenPowerStateToClient()
                }
                return START_STICKY
            }
            ACTION_SET_HOST_SCREEN_OFF -> {
                val targetOff = intent.getBooleanExtra(EXTRA_SCREEN_OFF_TARGET, false)
                setHostPhysicalScreenOff(targetOff = targetOff, reason = "local_ui_action")
                return START_STICKY
            }
            else -> {
                if (!_hostState.value.isRunning) {
                    stopSelf()
                }
                return START_NOT_STICKY
            }
        }
    }

    override fun onDestroy() {
        if (activeInstance === this) activeInstance = null
        mainHandler.removeCallbacks(congestionDecayRunnable)
        runCatching {
            clipboardManager?.removePrimaryClipChangedListener(clipboardListener)
        }
        runCatching {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
            dm?.unregisterDisplayListener(displayListener)
        }
        if (screenReceiverRegistered) {
            screenReceiverRegistered = false
            runCatching { unregisterReceiver(physicalPowerKeyReceiver) }
        }
        teardownInternal()
        serviceScope.cancel()
        super.onDestroy()
    }

    private fun handleStartHostIntent(intent: Intent) {
        val requestedMode = AndroidHostMode.fromPref(
            intent.getStringExtra(EXTRA_HOST_MODE)
                ?: WirelessAdbActivator.loadPreferredMode(applicationContext).prefValue
        )
        val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
        val resultData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(EXTRA_RESULT_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(EXTRA_RESULT_DATA)
        }
        val wantSynthetic = intent.getBooleanExtra(EXTRA_SYNTHETIC_MODE, false)
        val preferredPin = intent.getStringExtra(EXTRA_PREFERRED_PIN)?.trim().orEmpty()
            .ifEmpty { loadSavedHostPinPref() }
        val bindPort = intent.getIntExtra(EXTRA_BIND_PORT, OpenUUConstants.DEFAULT_PORT)

        val isEnhanced = requestedMode == AndroidHostMode.ENHANCED_MULTI_WINDOW
        val hasValidProjection = (resultCode == Activity.RESULT_OK && resultData != null)

        if (!isEnhanced && !hasValidProjection && !wantSynthetic) {
            _hostState.update { it.copy(lastError = L10n.t("hsvc.err_no_proj")) }
            stopSelf()
            return
        }

        // Start foreground BEFORE obtaining MediaProjection (strictly required on Android 14 / API 34+)
        val initialNotif = buildOngoingNotification(L10n.t("hsvc.notif_starting"))
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val fgType = if (!isEnhanced && hasValidProjection) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                } else {
                    0
                }
                if (fgType != 0) {
                    startForeground(NOTIF_ID, initialNotif, fgType)
                } else {
                    startForeground(NOTIF_ID, initialNotif)
                }
            } else {
                startForeground(NOTIF_ID, initialNotif)
            }
        } catch (t: Throwable) {
            emitHostLog(L10n.t("hsvc.log_fg_failed", t.message ?: ""))
            _hostState.update { it.copy(lastError = L10n.t("hsvc.err_fg_failed", t.message ?: "")) }
            stopSelf()
            return
        }

        // Clean up any previous projection / priv session before re-initializing
        stopActiveMediaStreams()
        privClient?.disconnect()
        privClient = null
        releaseProjectionAndVirtualDisplay()

        activeHostMode = requestedMode
        syntheticMode = !isEnhanced && wantSynthetic && !hasValidProjection
        hostQualityPreset = loadSavedHostQualityPref()
        resetStreamQuality()

        val (physW, physH, dpi) = queryDisplayMetrics()
        val (encW, encH, encScale) = ScreenCaptureEncoder.computeAlignedEncodeSizeWithScale(physW, physH, 1920)
        val scaledMirrorDpi = kotlin.math.round(dpi * encScale).toInt().coerceIn(140, 480)
        nominalBasicWidth = encW
        nominalBasicHeight = encH
        currentEncWidth = encW
        currentEncHeight = encH

        if (isEnhanced) {
            serviceScope.launch(Dispatchers.IO) {
                val (privPort, privToken) = WirelessAdbActivator.ensurePrivCredentials(applicationContext)
                val client = buildPrivDaemonClient(privPort, privToken)
                if (!client.connect()) {
                    _hostState.update {
                        it.copy(
                            hostMode = AndroidHostMode.ENHANCED_MULTI_WINDOW,
                            lastError = L10n.t("hsvc.err_enhanced_inactive")
                        )
                    }
                    WirelessAdbActivator.refreshStatusAsync(applicationContext)
                    mainHandler.post { stopHostCompletely() }
                    return@launch
                }
                val presetDpi = WirelessAdbActivator.loadVirtualWindowScale(applicationContext).baseDpi
                client.setVirtualWindowBaseDpi(presetDpi)
                privClient = client
                WirelessAdbActivator.refreshStatusAsync(applicationContext)
                mainHandler.post {
                    finishBindingHostRuntime(bindPort, preferredPin)
                }
            }
            return
        } else if (hasValidProjection) {
            try {
                val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                val mp = mpm.getMediaProjection(resultCode, resultData!!)
                if (mp == null) {
                    _hostState.update { it.copy(lastError = L10n.t("hsvc.err_proj_denied")) }
                    stopHostCompletely()
                    return
                }
                mp.registerCallback(projectionCallback, mainHandler)
                val vd = mp.createVirtualDisplay(
                    "OpenUUAndroidHost",
                    encW,
                    encH,
                    scaledMirrorDpi,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    null,
                    null,
                    mainHandler
                )
                mediaProjection = mp
                virtualDisplay = vd
            } catch (t: Throwable) {
                emitHostLog(L10n.t("hsvc.log_cap_err", t.message ?: ""))
                _hostState.update { it.copy(lastError = L10n.t("hsvc.err_cap_failed", t.message ?: "")) }
                stopHostCompletely()
                return
            }
        }

        finishBindingHostRuntime(bindPort, preferredPin)
    }

    private fun finishBindingHostRuntime(bindPort: Int, preferredPin: String) {
        if (hostRuntimeHandle == 0L) {
            OpenUUNativeBridge.nativeInitAndroidContext(applicationContext)
            OpenUUNativeBridge.nativeSetAppDirs(filesDir.absolutePath, cacheDir.absolutePath)
            val devName = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifBlank { "OpenUU-Android" }
            hostRuntimeHandle = OpenUUNativeBridge.nativeCreateRuntime(devName, this)
        }

        val handle = hostRuntimeHandle
        if (handle == 0L) {
            _hostState.update { it.copy(lastError = L10n.t("hsvc.err_runtime_failed")) }
            stopHostCompletely()
            return
        }

        OpenUUNativeBridge.nativeStopHost(handle)
        val started = OpenUUNativeBridge.nativeStartHost(handle, bindPort, preferredPin)
        val parsed = parsePortAndPin(started)
        if (parsed == null) {
            val fallbackStarted = OpenUUNativeBridge.nativeStartHost(handle, 0, preferredPin)
            val fallbackParsed = parsePortAndPin(fallbackStarted)
            if (fallbackParsed == null) {
                _hostState.update { it.copy(lastError = L10n.t("hsvc.err_bind_failed")) }
                stopHostCompletely()
                return
            }
            onHostBoundSuccess(fallbackParsed.first, fallbackParsed.second)
        } else {
            onHostBoundSuccess(parsed.first, parsed.second)
        }
    }

    private fun buildPrivDaemonClient(privPort: Int, privToken: String): PrivDaemonClient {
        return PrivDaemonClient(
            port = privPort,
            authToken = privToken,
            onAppsListJson = { appsJson ->
                val curHandle = hostRuntimeHandle
                if (curHandle != 0L) {
                    val rc = OpenUUNativeBridge.nativeSendAppListJson(curHandle, appsJson)
                    val count = runCatching { JSONArray(appsJson).length() }.getOrDefault(0)
                    emitHostLog("HOST_APPS_SENT mode=enhanced count=$count bytes=${appsJson.length} rc=$rc")
                }
            },
            onWindowTopologyJson = { topoJson ->
                val curHandle = hostRuntimeHandle
                if (curHandle != 0L) {
                    OpenUUNativeBridge.nativeSendWindowTopologyJson(curHandle, topoJson)
                    val winCount = runCatching { JSONArray(topoJson).length() }.getOrDefault(0)
                    emitHostLog("HOST_TOPO_SENT mode=enhanced windows=$winCount")
                    _hostState.update {
                        it.copy(
                            openWindowCount = winCount,
                            isStreamingScreen = winCount > 0
                        )
                    }
                    updateOngoingNotification()
                }
            },
            onVideoFrame = { windowId, codec, flags, ptsUs, w, h, bytes ->
                val curHandle = hostRuntimeHandle
                if (curHandle != 0L) {
                    val rc = OpenUUNativeBridge.nativeSendVideoFrame(
                        curHandle,
                        codec,
                        flags,
                        windowId,
                        ptsUs,
                        w,
                        h,
                        bytes,
                        bytes.size
                    )
                    if (rc == 0) {
                        val total = encodedFrameCounter.incrementAndGet()
                        if (total == 1L || total == 5L || total % 60L == 0L) {
                            if (total <= 5L) {
                                emitHostLog("HOST_VIDEO_SENT mode=enhanced win=$windowId frames=$total ${w}x${h} bytes=${bytes.size}")
                            }
                            _hostState.update { it.copy(encodedFrames = total) }
                        }
                    } else if (rc == 1) {
                        onCongestionDetected(windowId)
                    }
                }
            },
            onLog = { msg -> emitHostLog(msg) },
            onPermissionHint = { reason ->
                val a11ySvc = OpenUURemoteInputService.instance
                if (a11ySvc != null) {
                    emitHostLog(L10n.t("hsvc.log_input_fallback", reason))
                } else {
                    val mfr = Build.MANUFACTURER.lowercase()
                    val tip = when {
                        mfr.contains("xiaomi") || mfr.contains("redmi") || mfr.contains("poco") ->
                            L10n.t("hsvc.err_input_xiaomi")
                        mfr.contains("oppo") || mfr.contains("realme") || mfr.contains("oneplus") ->
                            L10n.t("hsvc.err_input_oppo")
                        else ->
                            L10n.t("hsvc.err_input_generic")
                    }
                    emitHostLog("$tip ($reason)")
                    _hostState.update { it.copy(lastError = tip) }
                }
            },
            onFallbackTouch = { displayId, displayW, displayH, normX, normY, eventType, button ->
                OpenUURemoteInputService.instance?.dispatchMouseOnDisplay(
                    displayId = displayId,
                    displayW = displayW,
                    displayH = displayH,
                    normX = normX,
                    normY = normY,
                    eventType = eventType,
                    button = button
                )
            },
            onFallbackScroll = { displayId, displayW, displayH, normX, normY, dx, dy, isContinuous ->
                OpenUURemoteInputService.instance?.dispatchScrollOnDisplay(
                    displayId = displayId,
                    displayW = displayW,
                    displayH = displayH,
                    normX = normX,
                    normY = normY,
                    deltaX = dx,
                    deltaY = dy,
                    isContinuous = isContinuous
                )
            },
            onScreenPowerChanged = { active, ok ->
                isScreenOffActive = active
                reconcileScreenOffWakeLock(active)
                _hostState.update { it.copy(isScreenOffActive = active) }
                updateOngoingNotification()
                pushHostScreenPowerStateToClient(if (!ok && !active) "failed" else "")
            },
            onDisconnected = {
                isScreenOffActive = false
                reconcileScreenOffWakeLock(false)
                _hostState.update { it.copy(isScreenOffActive = false) }
                pushHostScreenPowerStateToClient()
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW && _hostState.value.isRunning) {
                    emitHostLog(L10n.t("hsvc.log_priv_disc"))
                    WirelessAdbActivator.refreshStatusAsync(applicationContext)
                }
            }
        )
    }

    private fun onHostBoundSuccess(boundPort: Int, activePin: String) {
        saveHostPinPref(activePin)
        encodedFrameCounter.set(0L)
        val initialQualityBadge = computeEffectiveStreamParams().qualityBadge
        rawCoordStatus = ""
        _hostState.update {
            it.copy(
                isRunning = true,
                hostMode = activeHostMode,
                boundPort = boundPort,
                pin = activePin,
                coordStatus = L10n.t("hsvc.coord_registering"),
                connectedClientName = "",
                linkBadge = "",
                qualityBadge = initialQualityBadge,
                isPhysicalLanSession = false,
                allowLanScreenOff = allowLanScreenOffPref,
                isScreenOffActive = false,
                isStreamingScreen = false,
                openWindowCount = 0,
                encodedFrames = 0L,
                audioCaptureActive = false,
                lastError = ""
            )
        }
        emitHostLog("HOST_READY mode=${activeHostMode.prefValue} port=$boundPort pin=$activePin synthetic=$syntheticMode")
        updateOngoingNotification()
        refreshHostIdentityTicketDelayed()
    }

    private fun refreshHostIdentityTicketDelayed() {
        serviceScope.launch {
            var loggedTicket = false
            for (delayMs in listOf(400L, 1200L, 2500L, 5000L)) {
                delay(delayMs)
                val handle = hostRuntimeHandle
                if (handle == 0L || !_hostState.value.isRunning) break
                val snap = IdentitySnapshot.parse(OpenUUNativeBridge.nativeGetIdentityJson(handle))
                if (!loggedTicket && snap.hostTicket.startsWith("openuu://")) {
                    loggedTicket = true
                    emitHostLog("HOST_TICKET_READY ticket=${snap.hostTicket}")
                }
                if (snap.coordStatus.isNotBlank()) {
                    rawCoordStatus = snap.coordStatus
                }
                _hostState.update {
                    it.copy(
                        hostTicket = snap.hostTicket,
                        coordStatus = if (rawCoordStatus.isNotBlank()) L10n.translateCoreMessage(rawCoordStatus) else it.coordStatus
                    )
                }
            }
        }
    }

    // --- NativeCallbackListener (Host Side) ---

    override fun onStatus(msg: String) {
        emitHostLog(L10n.translateCoreMessage(msg))
        when {
            msg.startsWith("client connected:") -> {
                val remoteName = msg.removePrefix("client connected:")
                    .substringBefore("(")
                    .trim()
                    .ifBlank { L10n.t("hsvc.remote_device") }
                clientWantsAudio = true
                clientWantsMuteHost = false
                resetStreamQuality()
                val initialQualityBadge = computeEffectiveStreamParams().qualityBadge
                _hostState.update {
                    it.copy(
                        connectedClientName = remoteName,
                        isPhysicalLanSession = false,
                        allowLanScreenOff = allowLanScreenOffPref,
                        qualityBadge = initialQualityBadge,
                        lastError = ""
                    )
                }
                lastAppsPushedAtMs = 0L
                updateOngoingNotification()
                serviceScope.launch {
                    pushInstalledAppsToClient(force = true)
                    pushHostScreenPowerStateToClient()
                    refreshHostIdentityTicketDelayed()
                }
            }
            msg == "client disconnected" -> {
                resetStreamQuality()
                stopActiveMediaStreams()
                _hostState.update {
                    it.copy(
                        connectedClientName = "",
                        linkBadge = "",
                        isPhysicalLanSession = false,
                        isScreenOffActive = false,
                        isStreamingScreen = false,
                        openWindowCount = 0,
                        audioCaptureActive = false
                    )
                }
                updateOngoingNotification()
            }
        }
    }

    override fun onControl(json: String) {
        val evt = ControlEvent.parse(json)
        when (evt) {
            is ControlEvent.ListAppsReq -> {
                serviceScope.launch { pushInstalledAppsToClient(force = true) }
            }
            is ControlEvent.StartSession -> {
                emitHostLog(L10n.t("hsvc.log_open_req", activeHostMode.prefValue, evt.bundleId))
                serviceScope.launch { startStreamingSession(evt.bundleId) }
            }
            is ControlEvent.StopSession -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    privClient?.closeWindow(evt.windowId)
                } else if (evt.windowId == 0 || evt.windowId == activeWindowId) {
                    stopActiveMediaStreams()
                    sendEmptyWindowTopology()
                    _hostState.update {
                        it.copy(isStreamingScreen = false, openWindowCount = 0, audioCaptureActive = false)
                    }
                    updateOngoingNotification()
                }
            }
            is ControlEvent.RequestKeyframe -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    privClient?.requestKeyframe(evt.windowId)
                } else {
                    synchronized(streamLock) {
                        videoEncoder?.requestKeyframe()
                    }
                }
            }
            is ControlEvent.ResizeWindow -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    val baseDpi = WirelessAdbActivator.loadVirtualWindowScale(applicationContext).baseDpi
                    privClient?.resizeWindow(
                        windowId = evt.windowId,
                        width = kotlin.math.round(evt.width).toInt(),
                        height = kotlin.math.round(evt.height).toInt(),
                        dpi = baseDpi
                    )
                }
            }
            is ControlEvent.AudioControl -> {
                clientWantsAudio = evt.audioEnabled
                clientWantsMuteHost = evt.muteHost
                if (activeHostMode == AndroidHostMode.BASIC_FULLSCREEN) {
                    reconcileAudioCapture()
                }
            }
            is ControlEvent.LinkQuality -> {
                congestion.setLinkMode(evt.linkMode)
                currentRttMs = evt.rttMs
                currentPhysicalLan = evt.physicalLan
                val verifiedLan = isVerifiedPhysicalLanSession()
                val badge = formatHostLinkBadge(evt.linkMode, evt.rttMs)
                _hostState.update {
                    it.copy(
                        linkBadge = badge,
                        isPhysicalLanSession = verifiedLan,
                        allowLanScreenOff = allowLanScreenOffPref
                    )
                }
                if (!verifiedLan && isScreenOffActive) {
                    setHostPhysicalScreenOff(targetOff = false, reason = "link_no_longer_lan")
                } else {
                    pushHostScreenPowerStateToClient()
                }
                serviceScope.launch(Dispatchers.IO) {
                    applyEffectiveStreamParams("link_quality")
                }
            }
            is ControlEvent.HostScreenPowerReq -> {
                setHostPhysicalScreenOff(targetOff = evt.screenOff, reason = "client_req")
            }
            is ControlEvent.StreamQuality -> {
                clientQuality = evt
                emitHostLog(
                    L10n.t("hsvc.log_quality_req", evt.qualityMode, evt.maxLongEdge) +
                        "fps=${evt.maxFps} kbps=${evt.maxBitrateKbps} hevc=${evt.preferHevc} noHevc=${evt.hevcUnsupported}"
                )
                serviceScope.launch(Dispatchers.IO) {
                    applyEffectiveStreamParams("client_stream_quality")
                }
            }
            is ControlEvent.RelayBudget -> {
                if (congestion.setBudget(evt)) {
                    mainHandler.removeCallbacks(congestionDecayRunnable)
                    serviceScope.launch(Dispatchers.IO) { applyEffectiveStreamParams("relay_budget") }
                }
            }
            is ControlEvent.CongestionHint -> {
                onCongestionDetected(evt.windowId)
            }
            is ControlEvent.Mouse -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    val (normX, normY) = toNormalizedCoordsForWindow(evt.windowId, evt.x, evt.y)
                    privClient?.sendMouse(
                        windowId = evt.windowId,
                        normX = normX,
                        normY = normY,
                        eventType = evt.eventType,
                        button = evt.button
                    )
                } else {
                    val (normX, normY) = toNormalizedCoordsBasic(evt.x, evt.y)
                    OpenUURemoteInputService.instance?.dispatchMouse(
                        normX = normX,
                        normY = normY,
                        eventType = evt.eventType,
                        button = evt.button
                    )
                }
                if (evt.eventType == 1 || evt.eventType == 2) {
                    Log.d(TAG, "HOST_INPUT mouse win=${evt.windowId} type=${evt.eventType} btn=${evt.button}")
                }
            }
            is ControlEvent.Scroll -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    val (normX, normY) = toNormalizedCoordsForWindow(evt.windowId, evt.x, evt.y)
                    privClient?.sendScroll(
                        windowId = evt.windowId,
                        normX = normX,
                        normY = normY,
                        dx = evt.deltaX,
                        dy = evt.deltaY,
                        isContinuous = evt.isContinuous
                    )
                } else {
                    val (normX, normY) = toNormalizedCoordsBasic(evt.x, evt.y)
                    OpenUURemoteInputService.instance?.dispatchScroll(
                        normX = normX,
                        normY = normY,
                        deltaX = evt.deltaX,
                        deltaY = evt.deltaY,
                        isContinuous = evt.isContinuous
                    )
                }
            }
            is ControlEvent.Key -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    privClient?.sendKey(
                        windowId = evt.windowId,
                        keyCode = evt.keyCode,
                        isDown = evt.isDown,
                        modifiers = evt.modifiers
                    )
                } else {
                    OpenUURemoteInputService.instance?.dispatchKey(
                        keyCode = evt.keyCode,
                        isDown = evt.isDown,
                        modifiers = evt.modifiers
                    )
                }
            }
            is ControlEvent.TextCommit -> {
                if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                    commitTextViaClipboardPaste(evt.windowId, evt.text)
                } else {
                    OpenUURemoteInputService.instance?.dispatchTextCommit(evt.text)
                }
                emitHostLog("HOST_TEXT_COMMIT win=${evt.windowId} len=${evt.text.length} text=${evt.text}")
            }
            is ControlEvent.ClipboardSync -> {
                applyIncomingClipboard(evt)
            }
            is ControlEvent.FileDrop -> {
                serviceScope.launch { saveIncomingDroppedFile(evt) }
            }
            else -> Unit
        }
    }

    override fun onVideo(
        codec: Int,
        flags: Int,
        windowId: Int,
        timestampUs: Long,
        width: Int,
        height: Int,
        data: ByteArray
    ) = Unit

    override fun onAudio(
        codec: Int,
        flags: Int,
        channels: Int,
        sampleRate: Int,
        timestampUs: Long,
        data: ByteArray
    ) = Unit

    override fun onProbeResult(json: String) = Unit

    // --- Adaptive Stream Quality & Congestion Recovery ---

    private fun resetStreamQuality() {
        mainHandler.removeCallbacks(congestionDecayRunnable)
        clientQuality = null
        congestion.reset()
        currentPhysicalLan = false
        currentRttMs = 0
    }

    private fun computeEffectiveStreamParams(): EffectiveHostStreamParams {
        val network = congestion.state
        val mode = network.linkMode
        val hostResolved = hostQualityPreset.resolveForLink(mode, currentRttMs)
        var maxEdge = if (hostResolved.maxLongEdge > 0) hostResolved.maxLongEdge else 1920
        var fps = if (hostResolved.maxFps > 0) hostResolved.maxFps else 45
        var kbps = if (hostResolved.maxBitrateKbps > 0) hostResolved.maxBitrateKbps else 4500
        var preferHevc = hostResolved.preferHevc

        val cq = clientQuality
        if (cq != null) {
            if (cq.maxLongEdge > 0) maxEdge = minOf(maxEdge, cq.maxLongEdge)
            if (cq.maxFps > 0) fps = minOf(fps, cq.maxFps)
            if (cq.maxBitrateKbps > 0) kbps = minOf(kbps, cq.maxBitrateKbps)
            preferHevc = preferHevc || cq.preferHevc
        }

        when (network.level) {
            1 -> {
                maxEdge = minOf(maxEdge, 1280)
                fps = minOf(fps, 30)
                kbps = minOf(kbps, (kbps * 0.68).toInt().coerceAtLeast(650))
                preferHevc = true
            }
            2, 3 -> {
                maxEdge = minOf(maxEdge, 960)
                fps = minOf(fps, 24)
                kbps = minOf(kbps, (kbps * 0.48).toInt().coerceAtLeast(450))
                preferHevc = true
            }
        }

        // Highest-priority outer guard: never emit HEVC to a client that reports no HEVC decoder,
        // even during low-quality presets or congestion fallback.
        if (cq?.hevcUnsupported == true) {
            preferHevc = false
        }

        val requested = hostResolved.copy(
            maxLongEdge = maxEdge.coerceIn(720, 2560),
            maxFps = fps.coerceIn(if (network.isRelay) 15 else 20, 60),
            maxBitrateKbps = kbps.coerceIn(380, 12_000)
        )
        val limited = network.budget?.limit(mode, requested) ?: requested
        val clampedEdge = limited.maxLongEdge
        val clampedFps = limited.maxFps
        val clampedBps = limited.maxBitrateKbps * 1000

        val resTag = when {
            clampedEdge >= 2200 -> "2K"
            clampedEdge >= 1800 -> "1080P"
            clampedEdge >= 1500 -> "900P"
            clampedEdge >= 1200 -> "720P"
            else -> "540P"
        }
        val modePrefix = if (hostQualityPreset != StreamQualityPreset.AUTO) {
            hostQualityPreset.shortLabel
        } else if (cq != null && cq.qualityMode != 0) {
            StreamQualityPreset.fromModeCode(cq.qualityMode).shortLabel
        } else {
            L10n.t("quality.auto")
        }
        val badge = L10n.t("hsvc.quality_badge", modePrefix, resTag, clampedFps)
        return EffectiveHostStreamParams(
            maxLongEdge = clampedEdge,
            fps = clampedFps,
            bitrateBps = clampedBps,
            preferHevc = preferHevc,
            qualityBadge = badge
        )
    }

    private fun onCongestionDetected(windowId: Int) {
        val recovery = congestion.record(windowId, SystemClock.elapsedRealtime())
        if (recovery.requestKeyframe) {
            if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
                privClient?.requestKeyframe(windowId)
            } else {
                synchronized(streamLock) {
                    videoEncoder?.requestKeyframe()
                }
            }
        }

        if (recovery.lowerQuality) {
            mainHandler.removeCallbacks(congestionDecayRunnable)
            mainHandler.postDelayed(congestionDecayRunnable, 8_000L)
            serviceScope.launch(Dispatchers.IO) {
                applyEffectiveStreamParams("congestion_step")
            }
        }
    }

    // Link and budget callbacks may arrive together on different IO workers.
    // Re-evaluate under the same lock so only the first one restarts the encoder.
    @Synchronized
    private fun applyEffectiveStreamParams(reason: String, forceRestartBasic: Boolean = false) {
        val params = computeEffectiveStreamParams()
        _hostState.update { it.copy(qualityBadge = params.qualityBadge) }

        if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
            privClient?.updateStreamQuality(
                maxLongEdge = params.maxLongEdge,
                fps = params.fps,
                bitrateBps = params.bitrateBps,
                preferHevc = params.preferHevc
            )
            return
        }

        if (activeWindowId == 0) return
        val (physW, physH, dpi) = queryDisplayMetrics()
        val (nomW, nomH) = ScreenCaptureEncoder.computeAlignedEncodeSize(physW, physH, 1920)
        nominalBasicWidth = nomW
        nominalBasicHeight = nomH

        val (encW, encH, scale) = ScreenCaptureEncoder.computeAlignedEncodeSizeWithScale(
            physW,
            physH,
            params.maxLongEdge.coerceAtMost(1920)
        )
        val scaledDpi = kotlin.math.round(dpi * scale).toInt().coerceIn(110, 480)

        val canUpdateBitrateInPlace = synchronized(streamLock) {
            val existing = videoEncoder
            if (!forceRestartBasic &&
                existing != null &&
                encW == currentEncWidth &&
                encH == currentEncHeight &&
                existing.fps == params.fps &&
                existing.preferHevc == params.preferHevc
            ) {
                existing.updateBitrate(params.bitrateBps)
                true
            } else {
                false
            }
        }
        if (!canUpdateBitrateInPlace) {
            Log.i(
                TAG,
                "Applying basic stream params ($reason): ${encW}x${encH}@${params.fps}fps " +
                    "kbps=${params.bitrateBps / 1000} hevc=${params.preferHevc}"
            )
            restartBasicVideoStreamForParams(
                encW = encW,
                encH = encH,
                dpi = scaledDpi,
                fps = params.fps,
                bitrateBps = params.bitrateBps,
                preferHevc = params.preferHevc
            )
        }
    }

    // --- Streaming Pipeline ---

    @Synchronized
    private fun startStreamingSession(bundleId: String) {
        val handle = hostRuntimeHandle
        if (handle == 0L) return
        val params = computeEffectiveStreamParams()
        _hostState.update { it.copy(qualityBadge = params.qualityBadge) }

        if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
            val client = ensureConnectedPrivClient() ?: run {
                emitHostLog(L10n.t("hsvc.err_priv_unavail"))
                return
            }
            val isFullMirror = bundleId.isBlank() || bundleId == OpenUUConstants.FULL_DESKTOP_BUNDLE_ID
            if (isFullMirror) {
                val (physW, physH, dpi) = queryDisplayMetrics()
                client.openWindow(
                    bundleId = bundleId,
                    width = physW,
                    height = physH,
                    dpi = dpi,
                    maxLongEdge = params.maxLongEdge,
                    fps = params.fps,
                    bitrateBps = params.bitrateBps,
                    preferHevc = params.preferHevc
                )
            } else {
                val baseDpi = WirelessAdbActivator.loadVirtualWindowScale(applicationContext).baseDpi
                client.openWindow(
                    bundleId = bundleId,
                    width = ren.onekb.openuu.priv.OpenUUPrivServer.DEFAULT_APP_WINDOW_WIDTH,
                    height = ren.onekb.openuu.priv.OpenUUPrivServer.DEFAULT_APP_WINDOW_HEIGHT,
                    dpi = baseDpi,
                    maxLongEdge = params.maxLongEdge,
                    fps = params.fps,
                    bitrateBps = params.bitrateBps,
                    preferHevc = params.preferHevc
                )
            }
            return
        }

        // Basic Full-Screen Mode: always stream the entire default display cleanly
        val deviceLabel = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifBlank { "Android" }
        activeWindowId = OpenUUConstants.FULL_DESKTOP_WINDOW_ID
        activeWindowTitle = L10n.t("hsvc.full_phone_screen", deviceLabel)
        activeWindowIconB64 = ""

        val (physW, physH, dpi) = queryDisplayMetrics()
        val (nomW, nomH) = ScreenCaptureEncoder.computeAlignedEncodeSize(physW, physH, 1920)
        nominalBasicWidth = nomW
        nominalBasicHeight = nomH
        val (encW, encH, scale) = ScreenCaptureEncoder.computeAlignedEncodeSizeWithScale(
            physW,
            physH,
            params.maxLongEdge.coerceAtMost(1920)
        )
        val scaledMirrorDpi = kotlin.math.round(dpi * scale).toInt().coerceIn(110, 480)
        restartBasicVideoStreamForParams(
            encW = encW,
            encH = encH,
            dpi = scaledMirrorDpi,
            fps = params.fps,
            bitrateBps = params.bitrateBps,
            preferHevc = params.preferHevc
        )
        reconcileAudioCapture()

        _hostState.update {
            it.copy(
                isStreamingScreen = true,
                openWindowCount = 1,
                audioCaptureActive = audioEncoder?.isActive == true
            )
        }
        updateOngoingNotification()
    }

    private fun ensureConnectedPrivClient(): PrivDaemonClient? {
        val cur = privClient
        if (cur != null && cur.isConnected) return cur
        val (privPort, privToken) = WirelessAdbActivator.ensurePrivCredentials(applicationContext)
        val recreated = buildPrivDaemonClient(privPort, privToken)
        return if (recreated.connect()) {
            privClient = recreated
            recreated
        } else {
            null
        }
    }

    private fun restartBasicVideoStreamForParams(
        encW: Int,
        encH: Int,
        dpi: Int,
        fps: Int,
        bitrateBps: Int,
        preferHevc: Boolean
    ) {
        val handle = hostRuntimeHandle
        val winId = activeWindowId
        if (handle == 0L || winId == 0) return

        synchronized(streamLock) {
            currentEncWidth = encW
            currentEncHeight = encH
            val repW = nominalBasicWidth.takeIf { it > 0 } ?: encW
            val repH = nominalBasicHeight.takeIf { it > 0 } ?: encH

            virtualDisplay?.surface = null
            videoEncoder?.stop()
            videoEncoder = null

            val enc = ScreenCaptureEncoder(
                width = encW,
                height = encH,
                reportedWidth = repW,
                reportedHeight = repH,
                fps = fps,
                bitrateBps = bitrateBps,
                preferHevc = preferHevc,
                useSyntheticFrames = syntheticMode,
                onEncodedPacket = { codec, flags, ptsUs, w, h, bytes ->
                    val curWin = activeWindowId
                    val curHandle = hostRuntimeHandle
                    if (curHandle != 0L && curWin != 0) {
                        val rc = OpenUUNativeBridge.nativeSendVideoFrame(
                            curHandle,
                            codec,
                            flags,
                            curWin,
                            ptsUs,
                            w,
                            h,
                            bytes,
                            bytes.size
                        )
                        if (rc == 0) {
                            val total = encodedFrameCounter.incrementAndGet()
                            if (total == 1L || total == 5L || total % 60L == 0L) {
                                if (total <= 5L) {
                                    emitHostLog("HOST_VIDEO_SENT mode=basic frames=$total ${w}x${h} bytes=${bytes.size}")
                                }
                                _hostState.update { it.copy(encodedFrames = total) }
                            }
                        } else if (rc == 1) {
                            onCongestionDetected(curWin)
                        }
                    }
                }
            )

            val surface = enc.start()
            if (surface == null) {
                emitHostLog(L10n.t("hsvc.err_encoder_fail"))
                return
            }
            videoEncoder = enc

            if (!syntheticMode) {
                runCatching {
                    virtualDisplay?.resize(encW, encH, dpi)
                    virtualDisplay?.surface = surface
                }.onFailure {
                    emitHostLog(L10n.t("hsvc.log_vd_err", it.message ?: ""))
                }
            }

            publishBasicWindowTopology(repW, repH)
            enc.requestKeyframe()
        }
    }

    private fun reconcileAudioCapture() {
        val mp = mediaProjection
        synchronized(streamLock) {
            if (!clientWantsAudio || activeWindowId == 0 || mp == null) {
                audioEncoder?.stop()
                audioEncoder = null
                _hostState.update { it.copy(audioCaptureActive = false) }
                return
            }
            val existing = audioEncoder
            if (existing != null && existing.isActive) {
                existing.updateMuteHost(clientWantsMuteHost)
                return
            }
            val created = SystemAudioEncoder(
                context = applicationContext,
                mediaProjection = mp,
                onEncodedAudio = { codec, flags, ch, sr, ptsUs, bytes ->
                    val curHandle = hostRuntimeHandle
                    if (curHandle != 0L && activeWindowId != 0) {
                        OpenUUNativeBridge.nativeSendAudioFrame(
                            curHandle,
                            codec,
                            flags,
                            ch,
                            sr,
                            ptsUs,
                            bytes,
                            bytes.size
                        )
                    }
                }
            )
            val ok = created.start(clientWantsMuteHost)
            audioEncoder = if (ok) created else null
            _hostState.update { it.copy(audioCaptureActive = ok) }
        }
    }

    private fun publishBasicWindowTopology(encW: Int, encH: Int) {
        val handle = hostRuntimeHandle
        val winId = activeWindowId
        if (handle == 0L || winId == 0) return

        val logicalW = (encW / 2.0f).coerceAtLeast(160f)
        val logicalH = (encH / 2.0f).coerceAtLeast(160f)

        val arr = JSONArray().put(
            JSONObject().apply {
                put("window_id", winId.toLong() and 0xFFFF_FFFFL)
                put("parent_window_id", 0)
                put("kind", 0)
                put("rel_x", 0.0)
                put("rel_y", 0.0)
                put("width", logicalW.toDouble())
                put("height", logicalH.toDouble())
                put("title", activeWindowTitle)
                if (activeWindowIconB64.isNotBlank()) {
                    put("icon_png_b64", activeWindowIconB64)
                }
            }
        )
        OpenUUNativeBridge.nativeSendWindowTopologyJson(handle, arr.toString())
    }

    private fun sendEmptyWindowTopology() {
        val handle = hostRuntimeHandle
        if (handle != 0L) {
            OpenUUNativeBridge.nativeSendWindowTopologyJson(handle, "[]")
        }
    }

    private fun stopActiveMediaStreams() {
        activeWindowId = 0
        if (isScreenOffActive) {
            runCatching { privClient?.setPhysicalScreenOff(false) }
            isScreenOffActive = false
        }
        reconcileScreenOffWakeLock(false)
        runCatching { privClient?.closeAllWindows() }
        synchronized(streamLock) {
            runCatching { virtualDisplay?.surface = null }
            videoEncoder?.stop()
            videoEncoder = null
            audioEncoder?.stop()
            audioEncoder = null
        }
    }

    private fun releaseProjectionAndVirtualDisplay() {
        runCatching { virtualDisplay?.release() }
        virtualDisplay = null
        runCatching {
            mediaProjection?.unregisterCallback(projectionCallback)
            mediaProjection?.stop()
        }
        mediaProjection = null
    }

    private fun stopHostCompletely() {
        teardownInternal()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
        stopSelf()
    }

    private fun teardownInternal() {
        stopActiveMediaStreams()
        privClient?.disconnect()
        privClient = null
        releaseProjectionAndVirtualDisplay()
        val handle = hostRuntimeHandle
        hostRuntimeHandle = 0L
        if (handle != 0L) {
            runCatching { OpenUUNativeBridge.nativeStopHost(handle) }
            runCatching { OpenUUNativeBridge.nativeDestroyRuntime(handle) }
        }
        rawCoordStatus = ""
        _hostState.update {
            LocalHostUiState(
                isRunning = false,
                hostMode = WirelessAdbActivator.loadPreferredMode(applicationContext),
                pin = loadSavedHostPinPref(),
                coordStatus = L10n.t("hsvc.coord_off"),
                qualityBadge = L10n.t("quality.auto"),
                allowLanScreenOff = allowLanScreenOffPref
            )
        }
    }

    // --- App List, Clipboard & File Drop Helpers ---

    private fun pushInstalledAppsToClient(force: Boolean = false) {
        val handle = hostRuntimeHandle
        if (handle == 0L) return
        val now = System.currentTimeMillis()
        if (!force && now - lastAppsPushedAtMs < 900L) {
            return
        }
        lastAppsPushedAtMs = now

        if (activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
            val client = ensureConnectedPrivClient()
            if (client != null && client.requestApps()) {
                return
            }
        }

        // Basic Full-Screen Mode: expose ONLY the full phone screen so users never hit
        // Android 10-15 background-launch blocks or Dual-App WeChat "开哪个" chooser sheets.
        val devLabel = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifBlank { "Android" }
        val brandIconB64 = iconCacheB64.getOrPut(OpenUUConstants.FULL_DESKTOP_BUNDLE_ID) {
            encodeDrawableToBase64Png(applicationInfo.loadIcon(packageManager), 64)
        }
        val arr = JSONArray().put(
            JSONObject().apply {
                put("bundle_id", OpenUUConstants.FULL_DESKTOP_BUNDLE_ID)
                put("name", L10n.t("hsvc.full_phone_screen", devLabel))
                put("pid", 0)
                put("window_count", if (activeWindowId != 0) 1 else 0)
                put("icon_png_b64", brandIconB64)
            }
        )

        val jsonStr = arr.toString()
        val rc = OpenUUNativeBridge.nativeSendAppListJson(handle, jsonStr)
        emitHostLog("HOST_APPS_SENT mode=basic count=${arr.length()} bytes=${jsonStr.length} rc=$rc")
    }

    private fun toNormalizedCoordsBasic(logicalX: Float, logicalY: Float): Pair<Float, Float> {
        val repW = nominalBasicWidth.takeIf { it > 0 } ?: currentEncWidth
        val repH = nominalBasicHeight.takeIf { it > 0 } ?: currentEncHeight
        val lw = (repW / 2.0f).coerceAtLeast(1f)
        val lh = (repH / 2.0f).coerceAtLeast(1f)
        return (logicalX / lw).coerceIn(0f, 1f) to (logicalY / lh).coerceIn(0f, 1f)
    }

    private fun toNormalizedCoordsForWindow(windowId: Int, logicalX: Float, logicalY: Float): Pair<Float, Float> {
        val repW = nominalBasicWidth.takeIf { it > 0 } ?: currentEncWidth
        val repH = nominalBasicHeight.takeIf { it > 0 } ?: currentEncHeight
        val fallbackW = (repW / 2.0f).coerceAtLeast(1f)
        val fallbackH = (repH / 2.0f).coerceAtLeast(1f)
        val (lw, lh) = privClient?.logicalSizeForWindow(windowId, fallbackW, fallbackH) ?: (fallbackW to fallbackH)
        return (logicalX / lw.coerceAtLeast(1f)).coerceIn(0f, 1f) to
            (logicalY / lh.coerceAtLeast(1f)).coerceIn(0f, 1f)
    }

    private fun commitTextViaClipboardPaste(windowId: Int, text: String) {
        if (text.isEmpty()) return
        val hash = sha256Hex(text.toByteArray(Charsets.UTF_8))
        lastSyncedClipboardHash = hash
        mainHandler.post {
            runCatching {
                clipboardManager?.setPrimaryClip(ClipData.newPlainText("OpenUUInput", text))
            }
            mainHandler.postDelayed({
                privClient?.sendPasteKey(windowId)
            }, 35L)
        }
    }

    private fun applyIncomingClipboard(evt: ControlEvent.ClipboardSync) {
        if (evt.contentHash.isNotBlank() && evt.contentHash == lastSyncedClipboardHash) return
        if (evt.clipKind == 0 && evt.text.isNotEmpty()) {
            lastSyncedClipboardHash = evt.contentHash.ifBlank { sha256Hex(evt.text.toByteArray()) }
            mainHandler.post {
                runCatching {
                    clipboardManager?.setPrimaryClip(ClipData.newPlainText("OpenUU", evt.text))
                }
            }
            emitHostLog("HOST_CLIPBOARD_SYNC text_len=${evt.text.length} text=${evt.text}")
        } else if (evt.clipKind == 1 && evt.imageB64.isNotEmpty()) {
            runCatching {
                val bytes = Base64.decode(evt.imageB64, Base64.DEFAULT)
                val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: return@runCatching
                val savedName = "openuu_clip_${System.currentTimeMillis()}.png"
                val tmp = File(cacheDir, savedName)
                FileOutputStream(tmp).use { bmp.compress(Bitmap.CompressFormat.PNG, 100, it) }
                saveFileToDownloads(tmp, savedName, "image/png")
                emitHostLog(L10n.t("hsvc.log_clip_img", savedName))
            }
        }
    }

    private fun pushHostClipboardToClient() {
        val handle = hostRuntimeHandle
        if (handle == 0L) return
        val text = runCatching {
            val clip = clipboardManager?.primaryClip
            if (clip != null && clip.itemCount > 0) {
                clip.getItemAt(0).coerceToText(this)?.toString().orEmpty()
            } else {
                ""
            }
        }.getOrDefault("")
        if (text.isEmpty()) return
        val hash = sha256Hex(text.toByteArray(Charsets.UTF_8))
        if (hash == lastSyncedClipboardHash) return
        lastSyncedClipboardHash = hash
        OpenUUNativeBridge.nativeSendClipboardText(handle, hash, text)
    }

    private fun saveIncomingDroppedFile(evt: ControlEvent.FileDrop) {
        val src = File(evt.localPath)
        if (!src.exists() || !src.isFile) return
        val safeName = src.name.ifBlank { "openuu_${System.currentTimeMillis()}.bin" }
        val ok = saveFileToDownloads(src, safeName, "*/*")
        if (ok) {
            emitHostLog(L10n.t("hsvc.log_file_recv", safeName))
        }
    }

    private fun saveFileToDownloads(srcFile: File, displayName: String, mimeType: String): Boolean {
        return runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val values = ContentValues().apply {
                    put(MediaStore.Downloads.DISPLAY_NAME, displayName)
                    put(MediaStore.Downloads.MIME_TYPE, mimeType)
                    put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/OpenUU")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }
                val resolver = contentResolver
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return false
                resolver.openOutputStream(uri)?.use { out ->
                    FileInputStream(srcFile).use { input -> input.copyTo(out) }
                }
                values.clear()
                values.put(MediaStore.Downloads.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
                true
            } else {
                val dir = File(getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS), "OpenUU")
                dir.mkdirs()
                srcFile.copyTo(File(dir, displayName), overwrite = true)
                true
            }
        }.getOrDefault(false)
    }

    private fun queryDisplayMetrics(): Triple<Int, Int, Int> {
        val wm = getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            ?: return Triple(1080, 2400, 420)
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.maximumWindowMetrics.bounds
            val dpi = resources.configuration.densityDpi.coerceAtLeast(160)
            Triple(bounds.width().coerceAtLeast(320), bounds.height().coerceAtLeast(320), dpi)
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay?.getRealMetrics(dm)
            Triple(dm.widthPixels.coerceAtLeast(320), dm.heightPixels.coerceAtLeast(320), dm.densityDpi.coerceAtLeast(160))
        }
    }

    private fun encodeDrawableToBase64Png(drawable: Drawable?, sizePx: Int): String {
        if (drawable == null) return ""
        return runCatching {
            val bmp = if (drawable is BitmapDrawable && drawable.bitmap != null) {
                Bitmap.createScaledBitmap(drawable.bitmap, sizePx, sizePx, true)
            } else {
                val created = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888)
                val canvas = Canvas(created)
                drawable.setBounds(0, 0, sizePx, sizePx)
                drawable.draw(canvas)
                created
            }
            val out = ByteArrayOutputStream()
            bmp.compress(Bitmap.CompressFormat.PNG, 90, out)
            Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)
        }.getOrDefault("")
    }

    private fun parsePortAndPin(raw: String): Pair<Int, String>? {
        val idx = raw.indexOf(':')
        if (idx <= 0) return null
        val port = raw.substring(0, idx).toIntOrNull() ?: return null
        val pin = raw.substring(idx + 1).trim()
        if (port <= 0 || pin.isEmpty()) return null
        return port to pin
    }

    private fun loadSavedHostPinPref(): String {
        val prefs = getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
        val existing = prefs.getString("host_pin", "")?.trim().orEmpty()
        if (existing.isNotEmpty()) return existing
        val generated = OpenUUNativeBridge.nativeGenerateAccessCode(false).ifBlank { "123456" }
        prefs.edit().putString("host_pin", generated).apply()
        return generated
    }

    private fun saveHostPinPref(pin: String) {
        if (pin.isBlank()) return
        getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
            .edit()
            .putString("host_pin", pin.trim())
            .apply()
    }

    private fun loadSavedHostQualityPref(): StreamQualityPreset {
        val prefs = getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
        return StreamQualityPreset.fromPref(prefs.getString("host_quality_preset", "auto"))
    }

    private fun saveHostQualityPref(preset: StreamQualityPreset) {
        getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
            .edit()
            .putString("host_quality_preset", preset.prefValue)
            .apply()
    }

    private fun loadAllowLanScreenOffPref(): Boolean {
        val prefs = getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
        return prefs.getBoolean("allow_lan_screen_off", false)
    }

    private fun saveAllowLanScreenOffPref(allowed: Boolean) {
        getSharedPreferences("openuu_host_prefs", Context.MODE_PRIVATE)
            .edit()
            .putBoolean("allow_lan_screen_off", allowed)
            .apply()
    }

    private fun isActiveNetworkVpn(): Boolean {
        return runCatching {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return false
            val active = cm.activeNetwork ?: return false
            val caps = cm.getNetworkCapabilities(active) ?: return false
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        }.getOrDefault(false)
    }

    private fun isVerifiedPhysicalLanSession(): Boolean {
        return currentPhysicalLan && currentLinkMode == "lan" && !isActiveNetworkVpn()
    }

    private fun reconcileScreenOffWakeLock(keepCpuAwake: Boolean) {
        synchronized(streamLock) {
            if (keepCpuAwake) {
                if (cpuWakeLock?.isHeld != true) {
                    val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
                    val wl = pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "openuu:lan_screen_off")
                    wl?.setReferenceCounted(false)
                    runCatching { wl?.acquire(4 * 60 * 60 * 1000L) }
                    cpuWakeLock = wl
                }
            } else {
                runCatching {
                    if (cpuWakeLock?.isHeld == true) {
                        cpuWakeLock?.release()
                    }
                }
                cpuWakeLock = null
            }
        }
    }

    private fun setHostPhysicalScreenOff(targetOff: Boolean, reason: String) {
        val supported = activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW
        val verifiedLan = isVerifiedPhysicalLanSession()
        if (!targetOff) {
            val sent = runCatching { privClient?.setPhysicalScreenOff(false) ?: false }.getOrDefault(false)
            isScreenOffActive = false
            reconcileScreenOffWakeLock(false)
            _hostState.update {
                it.copy(
                    isPhysicalLanSession = verifiedLan,
                    allowLanScreenOff = allowLanScreenOffPref,
                    isScreenOffActive = false
                )
            }
            updateOngoingNotification()
            if (sent) {
                emitHostLog(L10n.t("hsvc.log_screen_restored", reason))
            }
            pushHostScreenPowerStateToClient("ok")
            return
        }

        if (!supported) {
            pushHostScreenPowerStateToClient("unsupported")
            return
        }
        if (!allowLanScreenOffPref) {
            emitHostLog(L10n.t("hsvc.log_screen_off_denied_pref"))
            pushHostScreenPowerStateToClient("disabled_on_host")
            return
        }
        if (!verifiedLan || _hostState.value.connectedClientName.isBlank()) {
            emitHostLog(L10n.t("hsvc.log_screen_off_denied_lan"))
            pushHostScreenPowerStateToClient("lan_only")
            return
        }

        val client = ensureConnectedPrivClient()
        if (client == null || !client.setPhysicalScreenOff(true)) {
            pushHostScreenPowerStateToClient("failed")
            return
        }
        reconcileScreenOffWakeLock(true)
        emitHostLog(L10n.t("hsvc.log_screen_off_on", reason))
    }

    private fun pushHostScreenPowerStateToClient(overrideHint: String = "") {
        val handle = hostRuntimeHandle
        if (handle == 0L || _hostState.value.connectedClientName.isBlank()) return
        val supported = activeHostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW
        val verifiedLan = isVerifiedPhysicalLanSession()
        val hint = overrideHint.ifBlank {
            when {
                !supported -> "unsupported"
                !verifiedLan -> "lan_only"
                !allowLanScreenOffPref -> "disabled_on_host"
                else -> "ok"
            }
        }
        OpenUUNativeBridge.nativeSendHostScreenPowerState(
            handle = handle,
            supported = supported,
            allowedByHost = allowLanScreenOffPref,
            physicalLan = verifiedLan,
            screenOffActive = isScreenOffActive,
            statusHint = hint
        )
    }

    private fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return digest.joinToString("") { "%02x".format(it) }
    }

    private fun formatHostLinkBadge(linkMode: String, rttMs: Int): String {
        val modeLabel = when (linkMode) {
            "lan" -> L10n.t("hsvc.link_lan")
            "p2p", "ipv6", "wan_direct" -> L10n.t("hsvc.link_p2p")
            "relay", "wan_relay" -> L10n.t("hsvc.link_relay")
            else -> linkMode.uppercase()
        }
        return if (rttMs > 0) "$modeLabel · ${rttMs}ms" else modeLabel
    }

    private fun refreshLocalizedUi() {
        ensureNotificationChannel()
        val cur = _hostState.value
        val qualityBadge = if (cur.isRunning) computeEffectiveStreamParams().qualityBadge else L10n.t("quality.auto")
        val coordText = when {
            !cur.isRunning -> L10n.t("hsvc.coord_off")
            rawCoordStatus.isNotBlank() -> L10n.translateCoreMessage(rawCoordStatus)
            else -> L10n.t("hsvc.coord_registering")
        }
        val linkText = if (cur.connectedClientName.isNotBlank() && cur.linkBadge.isNotBlank()) {
            formatHostLinkBadge(currentLinkMode, currentRttMs)
        } else {
            cur.linkBadge
        }
        _hostState.update {
            it.copy(
                coordStatus = coordText,
                qualityBadge = qualityBadge,
                linkBadge = linkText
            )
        }
        updateOngoingNotification()
    }

    // --- Foreground Notification ---

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
            val channel = NotificationChannel(
                CHANNEL_ID,
                L10n.t("hsvc.ch_name"),
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = L10n.t("hsvc.ch_desc")
                setShowBadge(false)
            }
            nm.createNotificationChannel(channel)
        }
    }

    private fun buildOngoingNotification(overrideBody: String? = null): Notification {
        val st = _hostState.value
        val modeTag = if (st.hostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW) {
            L10n.t("hsvc.mode_tag_enhanced")
        } else {
            L10n.t("hsvc.mode_tag_basic")
        }
        val body = overrideBody ?: when {
            st.connectedClientName.isNotBlank() && st.isStreamingScreen ->
                if (st.hostMode == AndroidHostMode.ENHANCED_MULTI_WINDOW && st.openWindowCount > 1) {
                    L10n.t("hsvc.notif_stream_multi", st.connectedClientName, st.openWindowCount)
                } else {
                    L10n.t("hsvc.notif_stream_single", st.connectedClientName, modeTag)
                }
            st.connectedClientName.isNotBlank() ->
                L10n.t("hsvc.notif_connected_idle", st.connectedClientName, modeTag)
            else ->
                L10n.t("hsvc.notif_waiting", modeTag, st.pin)
        }

        val openIntent = PendingIntent.getActivity(
            this,
            1,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stopIntent = PendingIntent.getService(
            this,
            2,
            Intent(this, AndroidHostService::class.java).apply { action = ACTION_STOP_HOST },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(L10n.t("hsvc.notif_title"))
            .setContentText(body)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openIntent)

        if (st.isScreenOffActive) {
            val wakeIntent = PendingIntent.getService(
                this,
                3,
                Intent(this, AndroidHostService::class.java).apply {
                    action = ACTION_SET_HOST_SCREEN_OFF
                    putExtra(EXTRA_SCREEN_OFF_TARGET, false)
                },
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            builder.addAction(0, L10n.t("host.wake_screen"), wakeIntent)
        }

        return builder
            .addAction(0, L10n.t("host.stop"), stopIntent)
            .build()
    }

    private fun updateOngoingNotification() {
        if (!_hostState.value.isRunning) return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        runCatching { nm.notify(NOTIF_ID, buildOngoingNotification()) }
    }
}
