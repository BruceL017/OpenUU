package ren.onekb.openuu

/** Native congestion hints and encoder rejections can arrive on different threads. */
internal class HostCongestion {
    data class State(
        val linkMode: String = "lan",
        val budget: ControlEvent.RelayBudget? = null,
        val level: Int = 0
    ) {
        val isRelay get() = linkMode == "wan_relay" || linkMode == "relay"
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
    fun setBudget(event: ControlEvent.RelayBudget): Boolean {
        if (!state.isRelay) return false
        val budget = event.takeIf { it.maxLongEdge > 0 || it.maxFps > 0 || it.maxBitrateKbps > 0 }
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
