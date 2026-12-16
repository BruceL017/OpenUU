package ren.onekb.openuu

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/** Decoder-thread only. Dropping even one reference requires a successfully queued IDR. */
internal class DecoderRecovery(
    private val nowMs: () -> Long,
    private val request: () -> Unit,
    private val schedule: (Long) -> Unit,
    private val cancel: () -> Unit
) {
    private var waiting = true
    private var pending = false
    private var nextRequestMs = 0L

    fun reset() {
        waiting = true
        nextRequestMs = 0L
        cancelPending()
    }

    private fun cancelPending() {
        if (pending) cancel()
        pending = false
    }

    fun canQueue(isIdr: Boolean) = isIdr || !waiting

    fun onCodecStarted() {
        // A restart can happen while the previous loss is still waiting for its retry.
        waiting = true
    }

    fun onQueued(isIdr: Boolean) {
        if (!isIdr) return
        waiting = false
        cancelPending()
    }

    fun onLoss() {
        waiting = true
        if (pending) return
        val now = nowMs()
        if (now < nextRequestMs) {
            pending = true
            schedule(nextRequestMs - now)
        } else {
            nextRequestMs = now + 350L
            request()
        }
    }

    // An initial request may precede host capture startup. Retry once even
    // on a static desktop, cancelling as soon as the decoder accepts an IDR.
    fun awaitReference() {
        if (!waiting || pending || nowMs() < nextRequestMs) return
        onLoss()
        pending = true
        schedule(700L)
    }

    fun onRetry() {
        if (!pending) return
        pending = false
        onLoss()
    }
}

class VideoDecoderSurface(
    private val isPopover: Boolean = false,
    private val onTelemetry: (VideoTelemetry) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onFirstFrameRendered: (() -> Unit)? = null
) {
    private companion object {
        const val TAG = "OpenUUVideoDecoder"
        const val CODEC_H264 = 1
        const val CODEC_HEVC = 2
        const val FLAG_KEYFRAME = 0x01
        const val MAX_CACHED_GOP_FRAMES = 16
        val START_CODE_4 = byteArrayOf(0, 0, 0, 1)
    }

    private class PendingEncodedPacket(
        val codecType: Int,
        val flags: Int,
        val timestampUs: Long,
        val width: Int,
        val height: Int,
        val data: ByteArray
    )

    private class CachedEncodedFrame(
        val codecType: Int,
        val flags: Int,
        val timestampUs: Long,
        val width: Int,
        val height: Int,
        val data: ByteArray,
        val isIdr: Boolean
    )

    private val handlerThread = HandlerThread(
        if (isPopover) "OpenUUPopoverDecoder" else "OpenUUVideoDecoder"
    ).apply { start() }
    private val handler = Handler(handlerThread.looper)
    private val released = AtomicBoolean(false)
    private val streamGeneration = AtomicLong(0L)

    val currentGeneration: Long
        get() = streamGeneration.get()

    private val inbox = DecoderInbox<PendingEncodedPacket>(
        capacity = MAX_PENDING_QUEUE_FRAMES,
        post = { handler.post(it) },
        onLoss = ::recoverLostReference,
        consume = { pkt ->
            if (!released.get()) processFrameOnThread(pkt.codecType, pkt.flags, pkt.timestampUs, pkt.width, pkt.height, pkt.data)
        }
    )
    private val retryResync: Runnable = object : Runnable {
        override fun run() { recovery.onRetry() }
    }
    private val recovery = DecoderRecovery(
        nowMs = SystemClock::uptimeMillis,
        request = { if (!released.get() && surface?.isValid == true) onRequestKeyframe() },
        schedule = { handler.postDelayed(retryResync, it) },
        cancel = { handler.removeCallbacks(retryResync) }
    )

    private fun recoverLostReference() {
        cachedGop.clear()
        cachedGopTruncated = false
        recovery.onLoss()
    }

    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var configuredCodecType: Int = 0
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var actualDecodedWidth: Int = 0
    private var actualDecodedHeight: Int = 0

    // Cached Annex-B parameter sets (without start codes) & latest GOP for instant Surface replay
    private var cachedVps: ByteArray? = null
    private var cachedSps: ByteArray? = null
    private var cachedPps: ByteArray? = null
    private val cachedGop = ArrayList<CachedEncodedFrame>(8)
    private var firstFrameNotified: Boolean = false
    private var cachedGopTruncated = false
    private var lastQueuedPtsUs: Long = 0L

    // Live telemetry
    private var totalDecodedFrames: Long = 0L
    private var statsWindowStartMs: Long = 0L
    private var statsFramesInWindow: Int = 0
    private var statsBytesInWindow: Long = 0L
    private var lastTelemetryEmitMs: Long = 0L
    private var currentFps: Int = 0
    private var currentBitrateMbps: Double = 0.0
    private var lastEmittedNominalW: Int = 0
    private var lastEmittedNominalH: Int = 0
    private var lastEmittedActualW: Int = 0
    private var lastEmittedActualH: Int = 0

    private val drainOutput: Runnable = object : Runnable {
        override fun run() {
            if (released.get() || surface?.isValid != true || codec == null) return
            try {
                outputDrain.poll()
            } catch (e: Throwable) {
                Log.w(TAG, "Tail output drain error", e)
                stopAndReleaseCodec()
                recoverLostReference()
            }
        }
    }
    private val outputDrain = DecoderOutputDrain(
        schedule = { handler.postDelayed(drainOutput, it) },
        cancel = { handler.removeCallbacks(drainOutput) },
        drain = {
            codec?.let { drainOutputLocked(it, configuredCodecType, configuredWidth, configuredHeight, waitOnEmptyQueue = true) }
        },
        bumpIdr = { data ->
            codec?.let {
                queueRawSliceLocked(it, data, lastQueuedPtsUs + 16_666L, isIdr = true, duplicate = true)
            }
        },
        requestKeyframe = { if (recovery.canQueue(false)) onRequestKeyframe() }
    )

    fun requestIfWaiting() {
        handler.post {
            if (!released.get() && surface?.isValid == true) recovery.awaitReference()
        }
    }

    fun attachSurface(newSurface: Surface?) {
        if (released.get()) return
        handler.post {
            if (released.get()) return@post
            if (newSurface?.isValid != true) {
                surface = null
                recovery.reset()
                stopAndReleaseCodec()
                return@post
            }
            if (surface === newSurface) {
                return@post
            }
            surface = newSurface
            firstFrameNotified = false
            totalDecodedFrames = 0L
            stopAndReleaseCodec()
            recovery.reset()

            if (configuredCodecType != 0 && configuredWidth > 0 && configuredHeight > 0 && hasCachedCsd(configuredCodecType)) {
                if (configureCodecLocked(configuredCodecType, configuredWidth, configuredHeight)) {
                    if (!replayCachedGopLocked()) return@post
                }
            }
            if (cachedGopTruncated && recovery.canQueue(false)) {
                recoverLostReference()
            } else {
                recovery.awaitReference()
            }
        }
    }

    fun resetStream() {
        if (released.get()) return
        streamGeneration.incrementAndGet()
        inbox.reset {
            stopAndReleaseCodec()
            cachedVps = null
            cachedSps = null
            cachedPps = null
            cachedGop.clear()
            cachedGopTruncated = false
            configuredCodecType = 0
            configuredWidth = 0
            configuredHeight = 0
            recovery.reset()
            firstFrameNotified = false
            totalDecodedFrames = 0L
            lastQueuedPtsUs = 0L
            statsWindowStartMs = 0L
            statsFramesInWindow = 0
            statsBytesInWindow = 0L
            lastTelemetryEmitMs = 0L
            currentFps = 0
            currentBitrateMbps = 0.0
            lastEmittedNominalW = 0
            lastEmittedNominalH = 0
            lastEmittedActualW = 0
            lastEmittedActualH = 0
        }
    }

    fun submitFrame(
        codecType: Int,
        flags: Int,
        timestampUs: Long,
        width: Int,
        height: Int,
        data: ByteArray
    ) {
        if (released.get() || data.isEmpty()) return
        inbox.submit(
            PendingEncodedPacket(codecType, flags, timestampUs, width, height, data),
            keyframe = (flags and FLAG_KEYFRAME) != 0
        )
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        inbox.reset {
            recovery.reset()
            surface = null
            cachedGop.clear()
            stopAndReleaseCodec()
            handlerThread.quitSafely()
        }
    }

    private fun replayCachedGopLocked(): Boolean {
        val activeCodec = codec ?: return true
        if (cachedGop.isEmpty()) return true
        for (frame in cachedGop) {
            if (!recovery.canQueue(frame.isIdr)) continue
            try {
                if (!queueRawSliceLocked(activeCodec, frame.data, frame.timestampUs, frame.isIdr)) {
                    recoverLostReference()
                    return false
                }
                recovery.onQueued(frame.isIdr)
                drainOutputLocked(activeCodec, frame.codecType, frame.width, frame.height)
            } catch (e: Throwable) {
                Log.w(TAG, "Cached GOP replay error", e)
                recoverLostReference()
                return false
            }
        }
        return true
    }

    private fun queueRawSliceLocked(
        activeCodec: MediaCodec,
        data: ByteArray,
        timestampUs: Long,
        isIdr: Boolean,
        duplicate: Boolean = false
    ): Boolean {
        var inIdx = activeCodec.dequeueInputBuffer(12_000L)
        if (inIdx < 0) {
            // A full output queue can hold all the decoder's input slots during a burst.
            drainOutputLocked(activeCodec, configuredCodecType, configuredWidth, configuredHeight)
            inIdx = activeCodec.dequeueInputBuffer(0L)
        }
        if (inIdx < 0) return false
        val inputBuf = checkNotNull(activeCodec.getInputBuffer(inIdx))
        inputBuf.clear()
        return if (inputBuf.capacity() < data.size) {
            Log.w(TAG, "Frame larger than MediaCodec input buffer (${data.size} > ${inputBuf.capacity()})")
            activeCodec.queueInputBuffer(inIdx, 0, 0, timestampUs, 0)
            false
        } else {
            inputBuf.put(data)
            val safePts = if (timestampUs > lastQueuedPtsUs) timestampUs else (lastQueuedPtsUs + 1_000L)
            val bufFlags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            activeCodec.queueInputBuffer(inIdx, 0, data.size, safePts, bufFlags)
            lastQueuedPtsUs = safePts
            // Even when another packet is pending, it may be dropped before
            // reaching MediaCodec. Never depend on the next input for output.
            if (!duplicate) outputDrain.queued(safePts, if (isIdr) data else null)
            true
        }
    }

    private fun processFrameOnThread(
        codecType: Int,
        flags: Int,
        timestampUs: Long,
        width: Int,
        height: Int,
        data: ByteArray
    ) {
        val nalus = splitAnnexBNalus(data)
        if (nalus.isEmpty()) return

        var csdChanged = false
        var hasSlice = false
        var isIdr = (flags and FLAG_KEYFRAME) != 0

        if (codecType == CODEC_HEVC) {
            for (nalu in nalus) {
                if (nalu.isEmpty()) continue
                val naluType = (nalu[0].toInt() shr 1) and 0x3F
                when (naluType) {
                    32 -> if (cachedVps == null || !cachedVps.contentEquals(nalu)) {
                        cachedVps = nalu
                        csdChanged = true
                    }
                    33 -> if (cachedSps == null || !cachedSps.contentEquals(nalu)) {
                        cachedSps = nalu
                        csdChanged = true
                    }
                    34 -> if (cachedPps == null || !cachedPps.contentEquals(nalu)) {
                        cachedPps = nalu
                        csdChanged = true
                    }
                    in 16..21 -> {
                        hasSlice = true
                        isIdr = true
                    }
                    in 0..9 -> {
                        hasSlice = true
                    }
                }
            }
        } else {
            for (nalu in nalus) {
                if (nalu.isEmpty()) continue
                val naluType = nalu[0].toInt() and 0x1F
                when (naluType) {
                    7 -> if (cachedSps == null || !cachedSps.contentEquals(nalu)) {
                        cachedSps = nalu
                        csdChanged = true
                    }
                    8 -> if (cachedPps == null || !cachedPps.contentEquals(nalu)) {
                        cachedPps = nalu
                        csdChanged = true
                    }
                    5 -> {
                        hasSlice = true
                        isIdr = true
                    }
                    1 -> {
                        hasSlice = true
                    }
                }
            }
        }

        val safeW = if (width > 0) width else configuredWidth.coerceAtLeast(if (isPopover) 160 else 1280)
        val safeH = if (height > 0) height else configuredHeight.coerceAtLeast(if (isPopover) 120 else 720)

        // Always cache the latest GOP BEFORE checking Surface readiness so static 1-frame right-click menus
        // whose packet arrives before Compose finishes attaching SurfaceTexture are replayed immediately!
        if (hasSlice) {
            if (isIdr || csdChanged || safeW != configuredWidth || safeH != configuredHeight) {
                cachedGop.clear()
                cachedGopTruncated = false
                cachedGop.add(
                    CachedEncodedFrame(
                        codecType = codecType,
                        flags = flags,
                        timestampUs = timestampUs,
                        width = safeW,
                        height = safeH,
                        data = data.copyOf(),
                        isIdr = isIdr
                    )
                )
            } else if (cachedGop.isNotEmpty() && cachedGop.size < MAX_CACHED_GOP_FRAMES) {
                cachedGop.add(
                    CachedEncodedFrame(
                        codecType = codecType,
                        flags = flags,
                        timestampUs = timestampUs,
                        width = safeW,
                        height = safeH,
                        data = data.copyOf(),
                        isIdr = false
                    )
                )
            } else if (cachedGop.isNotEmpty()) {
                cachedGopTruncated = true
            }
        }

        val needsReconfigure = codec == null ||
            codecType != configuredCodecType ||
            safeW != configuredWidth ||
            safeH != configuredHeight ||
            csdChanged

        if (needsReconfigure) {
            if (!hasCachedCsd(codecType) || surface == null || surface?.isValid != true) {
                configuredCodecType = codecType
                configuredWidth = safeW
                configuredHeight = safeH
                if (hasSlice && surface?.isValid == true) recovery.awaitReference()
                return
            }
            if (!configureCodecLocked(codecType, safeW, safeH)) {
                return
            }
        }

        if (!hasSlice) return
        if (!recovery.canQueue(isIdr)) {
            recovery.awaitReference()
            return
        }

        val activeCodec = codec ?: return
        val nowMs = System.currentTimeMillis()
        if (statsWindowStartMs == 0L) {
            statsWindowStartMs = nowMs
        }
        try {
            if (!queueRawSliceLocked(activeCodec, data, timestampUs, isIdr)) {
                recoverLostReference()
                return
            }
            recovery.onQueued(isIdr)
            statsBytesInWindow += data.size
            val queueEmpty = inbox.isEmpty()
            drainOutputLocked(activeCodec, codecType, safeW, safeH, waitOnEmptyQueue = queueEmpty)
        } catch (e: Throwable) {
            Log.e(TAG, "MediaCodec decode error, resetting decoder", e)
            stopAndReleaseCodec()
            recoverLostReference()
        }
    }

    private fun drainOutputLocked(
        activeCodec: MediaCodec,
        codecType: Int,
        width: Int,
        height: Int,
        waitOnEmptyQueue: Boolean = false
    ) {
        val info = MediaCodec.BufferInfo()
        var timeoutUs = when {
            totalDecodedFrames == 0L -> 8_000L
            totalDecodedFrames < 5L -> 3_000L
            waitOnEmptyQueue -> 2_500L
            else -> 0L
        }
        while (true) {
            val outIdx = activeCodec.dequeueOutputBuffer(info, timeoutUs)
            when {
                outIdx >= 0 -> {
                    timeoutUs = 0L
                    val isVideoFrame = (info.flags and (MediaCodec.BUFFER_FLAG_CODEC_CONFIG or MediaCodec.BUFFER_FLAG_END_OF_STREAM)) == 0
                    val render = isVideoFrame && surface?.isValid == true
                    activeCodec.releaseOutputBuffer(outIdx, render)
                    if (render) {
                        outputDrain.rendered(info.presentationTimeUs)
                        totalDecodedFrames++
                        statsFramesInWindow++
                        if (!firstFrameNotified) {
                            firstFrameNotified = true
                            onFirstFrameRendered?.invoke()
                        }
                        if (totalDecodedFrames == 1L || totalDecodedFrames == 5L || totalDecodedFrames % 50L == 0L) {
                            Log.i(TAG, "decoded_frames=$totalDecodedFrames actual=${actualDecodedWidth}x${actualDecodedHeight} nominal=${width}x${height} popover=$isPopover")
                        }
                        maybeEmitTelemetry(codecType, width, height)
                    }
                }
                outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val outFmt = activeCodec.outputFormat
                    runCatching {
                        val cropW = if (outFmt.containsKey("crop-right") && outFmt.containsKey("crop-left")) {
                            outFmt.getInteger("crop-right") - outFmt.getInteger("crop-left") + 1
                        } else 0
                        val cropH = if (outFmt.containsKey("crop-bottom") && outFmt.containsKey("crop-top")) {
                            outFmt.getInteger("crop-bottom") - outFmt.getInteger("crop-top") + 1
                        } else 0
                        actualDecodedWidth = if (cropW > 0) cropW else outFmt.getInteger(MediaFormat.KEY_WIDTH)
                        actualDecodedHeight = if (cropH > 0) cropH else outFmt.getInteger(MediaFormat.KEY_HEIGHT)
                    }
                    Log.i(TAG, "Output format changed: $outFmt (actual=${actualDecodedWidth}x${actualDecodedHeight})")
                    // Keep non-zero timeout right after format change when awaiting the very first frame!
                    timeoutUs = if (totalDecodedFrames == 0L) 8_000L else 0L
                }
                else -> break
            }
        }
    }

    private fun maybeEmitTelemetry(codecType: Int, width: Int, height: Int) {
        val now = System.currentTimeMillis()
        val elapsedMs = (now - statsWindowStartMs).coerceAtLeast(1L)
        if (elapsedMs >= 1000L) {
            currentFps = ((statsFramesInWindow * 1000.0) / elapsedMs).toInt()
            currentBitrateMbps = (statsBytesInWindow * 8.0) / (elapsedMs * 1000.0)
            statsWindowStartMs = now
            statsFramesInWindow = 0
            statsBytesInWindow = 0L
        }
        val dimsChanged = width != lastEmittedNominalW ||
            height != lastEmittedNominalH ||
            actualDecodedWidth != lastEmittedActualW ||
            actualDecodedHeight != lastEmittedActualH
        val shouldEmit = totalDecodedFrames <= 5L || dimsChanged || (now - lastTelemetryEmitMs) >= 500L
        if (shouldEmit) {
            lastTelemetryEmitMs = now
            lastEmittedNominalW = width
            lastEmittedNominalH = height
            lastEmittedActualW = actualDecodedWidth
            lastEmittedActualH = actualDecodedHeight
            val codecLabel = if (codecType == CODEC_HEVC) "HEVC" else "H.264"
            onTelemetry(
                VideoTelemetry(
                    generation = streamGeneration.get(),
                    codec = codecLabel,
                    fps = if (currentFps > 0) currentFps else statsFramesInWindow,
                    bitrateMbps = currentBitrateMbps,
                    width = width,
                    height = height,
                    actualWidth = actualDecodedWidth,
                    actualHeight = actualDecodedHeight,
                    decodedFrames = totalDecodedFrames
                )
            )
        }
    }

    private fun hasCachedCsd(codecType: Int): Boolean {
        return if (codecType == CODEC_HEVC) {
            cachedVps != null && cachedSps != null && cachedPps != null
        } else {
            cachedSps != null && cachedPps != null
        }
    }

    private fun clampDimensionsToLongEdge(width: Int, height: Int, maxEdge: Int): Pair<Int, Int> {
        val longEdge = maxOf(width, height)
        if (longEdge <= maxEdge || longEdge <= 0) return width to height
        val scale = maxEdge.toFloat() / longEdge.toFloat()
        val cw = ((width * scale).toInt() / 2 * 2).coerceAtLeast(64)
        val ch = ((height * scale).toInt() / 2 * 2).coerceAtLeast(64)
        return cw to ch
    }

    private fun findPreferredDecoderName(mime: String, width: Int, height: Int): String? {
        return runCatching {
            val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            var swCandidate: String? = null
            var hwSupportsSize = false
            // Packet header carries nominal 2x Retina logical size (e.g. 3456x2234) even when the actual SPS
            // is downscaled to 1920/1280/960; check hardware capability against <=1920 probe as well so mid-range
            // phones never fall back to slow CPU software decoding on Retina Mac streams!
            val (probeW, probeH) = if (!isPopover) clampDimensionsToLongEdge(width, height, 1920) else (width to height)

            for (info in infos) {
                if (info.isEncoder) continue
                if (info.supportedTypes.none { it.equals(mime, ignoreCase = true) }) continue
                val nameLower = info.name.lowercase()
                val isSw = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isSoftwareOnly
                } else {
                    nameLower.startsWith("c2.android.") || nameLower.startsWith("omx.google.")
                }
                val vc = runCatching { info.getCapabilitiesForType(mime)?.videoCapabilities }.getOrNull()
                val exactOk = runCatching { vc?.isSizeSupported(width, height) ?: true }.getOrDefault(true)
                val probeOk = exactOk || (!isPopover && runCatching {
                    vc?.isSizeSupported(probeW, probeH) ?: true
                }.getOrDefault(true))

                if (isSw) {
                    if (swCandidate == null && (exactOk || probeOk)) {
                        swCandidate = info.name
                    }
                } else if (probeOk) {
                    hwSupportsSize = true
                }
            }

            // Use Android's official C2 software decoder for compact popovers/menus (avoids VPU session contention
            // and small-dimension rejections on Qualcomm/MTK hardware decoders) or when hardware rejects the size.
            if (isPopover || !hwSupportsSize) swCandidate else null
        }.getOrNull()
    }

    private fun configureCodecLocked(codecType: Int, width: Int, height: Int): Boolean {
        val targetSurface = surface
        if (targetSurface == null || !targetSurface.isValid) return false
        stopAndReleaseCodec()

        val mime = if (codecType == CODEC_HEVC) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        fun buildFormat(fmtW: Int, fmtH: Int, withLowLatency: Boolean): MediaFormat {
            val fmt = MediaFormat.createVideoFormat(mime, fmtW, fmtH)
            fmt.setInteger(MediaFormat.KEY_PRIORITY, 0)
            fmt.setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
            if (withLowLatency) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                fmt.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                fmt.setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                fmt.setInteger("vendor.mtk-ext-dec-low-latency.enable", 1)
                fmt.setInteger("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req", 1)
            }
            if (codecType == CODEC_HEVC) {
                val out = ByteArrayOutputStream()
                cachedVps?.let { out.write(START_CODE_4); out.write(it) }
                cachedSps?.let { out.write(START_CODE_4); out.write(it) }
                cachedPps?.let { out.write(START_CODE_4); out.write(it) }
                fmt.setByteBuffer("csd-0", ByteBuffer.wrap(out.toByteArray()))
            } else {
                cachedSps?.let { sps ->
                    val b = ByteArray(4 + sps.size)
                    System.arraycopy(START_CODE_4, 0, b, 0, 4)
                    System.arraycopy(sps, 0, b, 4, sps.size)
                    fmt.setByteBuffer("csd-0", ByteBuffer.wrap(b))
                }
                cachedPps?.let { pps ->
                    val b = ByteArray(4 + pps.size)
                    System.arraycopy(START_CODE_4, 0, b, 0, 4)
                    System.arraycopy(pps, 0, b, 4, pps.size)
                    fmt.setByteBuffer("csd-1", ByteBuffer.wrap(b))
                }
            }
            return fmt
        }

        val preferredName = findPreferredDecoderName(mime, width, height)
        // Prefer <=1920 initial MediaFormat hint for non-popover streams so hardware decoders don't
        // pre-allocate giant 5K (16MB+/frame) buffer pools when nominal 2x Retina dimensions are 5120x2880;
        // the decoder dynamically sizes buffers to the actual SPS resolution on INFO_OUTPUT_FORMAT_CHANGED.
        val sizeTries = buildList {
            if (!isPopover && maxOf(width, height) > 1920) {
                add(clampDimensionsToLongEdge(width, height, 1920))
            }
            add(width to height)
        }.distinct()

        fun instantiateDecoder(byName: String?): MediaCodec {
            return if (byName != null) {
                MediaCodec.createByCodecName(byName)
            } else {
                MediaCodec.createDecoderByType(mime)
            }
        }

        fun tryConfigureAndStart(byName: String?): MediaCodec? {
            for ((tryW, tryH) in sizeTries) {
                for (lowLatency in listOf(true, false)) {
                    var mc: MediaCodec? = null
                    try {
                        mc = instantiateDecoder(byName)
                        mc.configure(buildFormat(tryW, tryH, withLowLatency = lowLatency), targetSurface, null, 0)
                        mc.start()
                        return mc
                    } catch (e: Throwable) {
                        runCatching { mc?.release() }
                        if (tryW == sizeTries.last().first && !lowLatency) {
                            Log.w(TAG, "Configure failed for decoder=${byName ?: mime} ${tryW}x${tryH}", e)
                        }
                    }
                }
            }
            return null
        }

        val started = (if (preferredName != null) tryConfigureAndStart(preferredName) else null)
            ?: tryConfigureAndStart(null)
        if (started == null) {
            Log.e(TAG, "Failed to configure any MediaCodec for $mime ${width}x${height}")
            stopAndReleaseCodec()
            return false
        }

        codec = started
        configuredCodecType = codecType
        configuredWidth = width
        configuredHeight = height
        recovery.onCodecStarted()
        lastQueuedPtsUs = 0L
        Log.i(TAG, "Configured $mime decoder ${width}x${height} (${started.name}) popover=$isPopover")
        return true
    }

    private fun stopAndReleaseCodec() {
        outputDrain.reset()
        actualDecodedWidth = 0
        actualDecodedHeight = 0
        val active = codec ?: return
        codec = null
        try {
            active.stop()
        } catch (_: Throwable) {
        }
        try {
            active.release()
        } catch (_: Throwable) {
        }
    }

    private fun splitAnnexBNalus(data: ByteArray): List<ByteArray> {
        val starts = ArrayList<Int>(8)
        val lengths = ArrayList<Int>(8)
        var i = 0
        val n = data.size
        while (i + 3 <= n) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte()) {
                if (i + 3 < n && data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte()) {
                    starts.add(i)
                    lengths.add(4)
                    i += 4
                    continue
                } else if (data[i + 2] == 1.toByte()) {
                    starts.add(i)
                    lengths.add(3)
                    i += 3
                    continue
                }
            }
            i++
        }
        if (starts.isEmpty()) return emptyList()
        val result = ArrayList<ByteArray>(starts.size)
        for (idx in starts.indices) {
            val payloadStart = starts[idx] + lengths[idx]
            val payloadEnd = if (idx + 1 < starts.size) starts[idx + 1] else n
            if (payloadEnd > payloadStart) {
                result.add(data.copyOfRange(payloadStart, payloadEnd))
            }
        }
        return result
    }
}
