package ren.onekb.openuu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DecoderSchedulingTest {
    private val handler = ArrayDeque<() -> Unit>()
    private val events = mutableListOf<String>()

    private fun runHandler() {
        while (handler.isNotEmpty()) handler.removeFirst().invoke()
    }

    @Test
    fun queuedDrainCannotTakeTheFirstIdrOfANewDesktop() {
        val queue = DecoderInbox<String>(6, handler::addLast, { events += "loss" }, { events += it })
        queue.submit("old", false)
        queue.reset { events += "reset" }
        queue.submit("idr", true)
        queue.submit("delta", false)
        runHandler()
        assertEquals(listOf("reset", "idr", "delta"), events)
    }

    @Test
    fun resetDuringAnActiveDrainKeepsTheNewGopAfterTheBarrier() {
        lateinit var queue: DecoderInbox<String>
        queue = DecoderInbox(6, handler::addLast, { events += "loss" }) {
            events += it
            if (it == "old") {
                queue.reset { events += "reset" }
                queue.submit("new", true)
            }
        }
        queue.submit("old", true)
        queue.submit("stale", false)
        runHandler()
        assertEquals(listOf("old", "reset", "new"), events)
    }

    @Test
    fun overflowSignalsLossUnlessANewerIdrArrives() {
        val queue = DecoderInbox<String>(2, handler::addLast, { events += "loss" }, { events += it })
        repeat(3) { queue.submit("p$it", false) }
        runHandler()
        repeat(3) { queue.submit("p$it", false) }
        queue.submit("new", true)
        runHandler()
        assertEquals(listOf("loss", "p2", "new"), events)
    }

    private var delay: Long? = null
    private var now = 0L
    private var renderedAt = Long.MAX_VALUE
    private var pts = 0L
    private val drain: DecoderOutputDrain = DecoderOutputDrain(
        schedule = { delay = it },
        cancel = { delay = null },
        drain = { attemptOutput() },
        bumpIdr = { events += "bump" },
        requestKeyframe = { events += "request" }
    )

    private fun attemptOutput() {
        if (now >= renderedAt) {
            events += "render"
            drain.rendered(pts)
        }
    }

    private fun pollUntilIdle() {
        while (delay != null) {
            now += checkNotNull(delay)
            delay = null
            drain.poll()
            check(now < 1000L)
        }
    }

    @Test
    fun delayedFinalPictureDoesNotNeedAnotherInput() {
        pts = 600464170008L
        renderedAt = 150L
        drain.queued(pts, null)
        drain.rendered(pts - 1)
        pollUntilIdle()
        assertEquals(listOf("render"), events)
        assertTrue(now in 150L..250L)
    }

    @Test
    fun heldKeyframeIsBumpedLocallyAndTheDuplicateCannotLoop() {
        pts = 1L
        renderedAt = 25L
        drain.queued(pts, byteArrayOf(1))
        pollUntilIdle()
        assertEquals(listOf("bump", "render"), events)
        drain.rendered(16_667L)
        drain.poll()
        assertEquals(2, events.size)
    }

    @Test
    fun stalledDeltaRequestsOneRefreshWithoutReplayingIt() {
        drain.queued(1L, null)
        pollUntilIdle()
        drain.poll()
        assertEquals(listOf("request"), events)
        assertTrue(now in 350L..400L)
    }

    @Test
    fun aStalledReplacementIdrCannotCauseARequestLoop() {
        drain.queued(1L, null)
        pollUntilIdle()
        drain.queued(2L, byteArrayOf(1))
        pollUntilIdle()
        assertEquals(listOf("request", "bump", "bump"), events)
    }

    @Test
    fun replacedOrResetOutputCannotTriggerStaleRefresh() {
        drain.queued(1L, byteArrayOf(1))
        drain.queued(2L, null)
        drain.rendered(2L)
        pollUntilIdle()
        drain.queued(3L, null)
        drain.reset()
        drain.poll()
        assertTrue(events.isEmpty())
    }
}
