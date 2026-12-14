package ren.onekb.openuu

// Allow ~0.08 bits per encoded pixel per frame. Use Long for the intermediate
// product and the real aligned dimensions, not the source display size.
internal fun lockedFrameRate(width: Int, height: Int, bitrateBps: Int, fpsCap: Int): Int {
    val pixels = width.toLong().coerceAtLeast(1) * height.coerceAtLeast(1)
    return (bitrateBps * 100L / (8L * pixels)).coerceIn(1L, fpsCap.coerceIn(1, 60).toLong()).toInt()
}

/** Native congestion hints and encoder rejections can arrive on different threads. */
internal class HostCongestion {
    data class State(
        val linkMode: String = "lan",
        val budget: ControlEvent.RelayBudget? = null,
        val level: Int = 0,
        val directBudget: ControlEvent.RelayBudget? = null
    ) {
        val isRelay get() = linkMode == "wan_relay" || linkMode == "relay"

        fun resolve(
            host: StreamQualityPreset,
            client: ControlEvent.StreamQuality?,
            rttMs: Int
        ): ResolvedStreamQuality {
            val viewer = StreamQualityPreset.fromModeCode(client?.qualityMode ?: 0)
            val locked = host == StreamQualityPreset.LOCKED || viewer == StreamQualityPreset.LOCKED
            val preset = when {
                locked -> StreamQualityPreset.LOCKED
                host != StreamQualityPreset.AUTO -> host
                else -> viewer
            }
            // Auto's resolution is a moving network estimate. Neither endpoint
            // should impose that estimate on a lock requested by the other.
            val local = if (locked && host == StreamQualityPreset.AUTO) preset else host
            val profile = local.resolveForLink(linkMode, rttMs)
            var edge = profile.maxLongEdge
            var fps = profile.maxFps
            var kbps = profile.maxBitrateKbps
            var hevc = profile.preferHevc
            if (client != null) {
                if (client.maxLongEdge > 0 && (!locked || viewer != StreamQualityPreset.AUTO)) {
                    edge = minOf(edge, client.maxLongEdge)
                }
                if (client.maxFps > 0) fps = minOf(fps, client.maxFps)
                if (client.maxBitrateKbps > 0) kbps = minOf(kbps, client.maxBitrateKbps)
                hevc = hevc || client.preferHevc
            }
            when (level) {
                1 -> {
                    if (!locked) edge = minOf(edge, 1280)
                    fps = minOf(fps, 30)
                    kbps = minOf(kbps, (kbps * 0.68).toInt().coerceAtLeast(650))
                    hevc = true
                }
                2, 3 -> {
                    if (!locked) edge = minOf(edge, 960)
                    fps = minOf(fps, 24)
                    kbps = minOf(kbps, (kbps * 0.48).toInt().coerceAtLeast(450))
                    hevc = true
                }
            }
            val requested = ResolvedStreamQuality(
                qualityMode = preset.modeCode,
                maxLongEdge = edge.coerceIn(if (locked) 640 else 720, 2560),
                maxFps = fps.coerceIn(if (locked) 1 else if (isRelay) 15 else 20, 60),
                maxBitrateKbps = kbps.coerceIn(if (locked) 100 else 380, 12_000),
                preferHevc = hevc && client?.hevcUnsupported != true
            )
            val cap = if (locked && linkMode == "wan_direct") directBudget else budget
            return cap?.limit(linkMode, requested) ?: requested
        }
    }

    data class Recovery(val requestKeyframe: Boolean, val lowerQuality: Boolean)

    @Volatile
    var state = State()
        private set
    private val lastKeyframeMs = mutableMapOf<Int, Long>()
    private var lastStepMs: Long? = null

    @Synchronized
    fun reset(linkMode: String = "lan") {
        state = State(linkMode)
        lastStepMs = null
        lastKeyframeMs.clear()
    }

    @Synchronized
    fun setLinkMode(mode: String) {
        if (mode == state.linkMode) return // RTT refresh on the same path
        if (state.isRelay && State(mode).isRelay) {
            state = state.copy(linkMode = mode)
        } else {
            reset(mode)
        }
    }

    @Synchronized
    fun setBudget(event: ControlEvent.RelayBudget, locked: Boolean = false): Boolean {
        val budget = event.takeIf { it.maxLongEdge > 0 || it.maxFps > 0 || it.maxBitrateKbps > 0 }
        // The first budget can arrive before the viewer's preference. Cache it
        // until the lock is selected. Legacy direct modes still use local backoff.
        if (state.linkMode == "wan_direct" && state.directBudget != budget) {
            state = state.copy(directBudget = budget)
            return locked
        }
        if (!state.isRelay) return false
        if (budget == state.budget) return false
        state = state.copy(budget = budget, level = 0)
        lastStepMs = null
        return true
    }

    @Synchronized
    fun record(windowId: Int, nowMs: Long): Recovery {
        // A lost reference frame affects only its own decoder. Rate-limit the
        // rc=1 + hint pair per window, independently of the shared quality step.
        lastKeyframeMs.entries.removeAll { nowMs - it.value >= 900L }
        val keyframe = windowId !in lastKeyframeMs
        if (keyframe) lastKeyframeMs[windowId] = nowMs

        // Relay budgets already include the transport's congestion response.
        if (state.budget != null || lastStepMs?.let { nowMs - it < 900L } == true) {
            return Recovery(keyframe, false)
        }
        lastStepMs = nowMs
        if (state.level >= 2) return Recovery(keyframe, false)
        state = state.copy(level = state.level + 1)
        return Recovery(keyframe, true)
    }

    @Synchronized
    fun decay(nowMs: Long): Boolean {
        val last = lastStepMs ?: return false
        if (state.level == 0 || nowMs - last < 7_500L) return false
        state = state.copy(level = state.level - 1)
        return true
    }
}
