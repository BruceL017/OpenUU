package ren.onekb.openuu

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

internal enum class RouteNotice { OPTIMIZING, SUCCEEDED, TIMED_OUT }

/** Main-thread, per-session UI state. Native path discovery outlives the indicator. */
internal class RouteOptimization(private val scope: CoroutineScope) {
    private val current = MutableStateFlow<RouteNotice?>(null)
    val notice = current.asStateFlow()
    private var relayed = false
    private var timer: Job? = null

    fun onLinkMode(mode: String) {
        val relay = when (mode) {
            "wan_relay", "relay" -> true
            "wan_direct" -> false
            else -> return reset()
        }
        // RTT samples repeat the selected mode, including after the notice
        // has expired. Only a real transition starts a new timer.
        if (relayed == relay) return
        relayed = relay
        timer?.cancel()
        current.value = if (relay) RouteNotice.OPTIMIZING else RouteNotice.SUCCEEDED
        timer = scope.launch {
            if (relay) {
                delay(60_000L)
                current.value = RouteNotice.TIMED_OUT
            }
            delay(3_000L)
            // Keep relayed true after timeout so a later upgrade still shows.
            current.value = null
        }
    }

    fun reset() {
        timer?.cancel()
        timer = null
        relayed = false
        current.value = null
    }
}
