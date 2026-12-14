package ren.onekb.openuu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DecoderRecoveryTest {
    private var now = 100L
    private val requests = mutableListOf<Long>()
    private val delays = mutableListOf<Long>()
    private var cancellations = 0
    private val recovery = DecoderRecovery(
        nowMs = { now },
        request = { requests.add(now) },
        schedule = { delays.add(it) },
        cancel = { cancellations++ }
    )

    @Test
    fun failedIdrCannotRestoreTheReferenceChain() {
        assertFalse(recovery.canQueue(false))
        assertTrue(recovery.canQueue(true))
        recovery.onQueued(true)
        assertTrue(recovery.canQueue(false))
        recovery.onLoss()
        assertFalse(recovery.canQueue(false))
        assertTrue(recovery.canQueue(true))
        recovery.onLoss() // The replacement IDR timed out at the codec.
        assertFalse(recovery.canQueue(false))
        recovery.onQueued(true)
        assertTrue(recovery.canQueue(false))
    }

    @Test
    fun secondBurstGetsOneTrailingRequestEvenWhenVideoGoesIdle() {
        recovery.onLoss()
        recovery.onQueued(true)
        now = 180
        recovery.onLoss()
        now = 240
        recovery.onLoss()
        recovery.onCodecStarted()
        assertEquals(listOf(100L), requests)
        assertEquals(listOf(270L), delays)
        now = 450
        recovery.onRetry()
        recovery.onRetry()
        assertEquals(listOf(100L, 450L), requests)
        assertFalse(recovery.canQueue(false))
    }

    @Test
    fun acceptedIdrCancelsRetryButDoesNotBypassRateLimit() {
        recovery.onLoss()
        now = 120
        recovery.onLoss()
        recovery.onQueued(true)
        recovery.onRetry()
        assertEquals(1, cancellations)
        assertEquals(listOf(100L), requests)
        now = 400
        recovery.onLoss()
        assertEquals(listOf(330L, 50L), delays)
    }

    @Test
    fun surfaceOrStreamResetDiscardsOldTimerAndCooldown() {
        recovery.onLoss()
        recovery.onLoss()
        recovery.reset()
        recovery.onRetry()
        assertEquals(1, cancellations)
        assertFalse(recovery.canQueue(false))
        now = 110
        recovery.onLoss()
        assertEquals(listOf(100L, 110L), requests)
    }

    @Test
    fun attachingAndSelectingBeforeFirstFrameRequestOnlyOneIdrAndOneRetry() {
        recovery.awaitReference()
        recovery.awaitReference()
        now += 700L
        recovery.onRetry()
        recovery.onRetry()
        assertEquals(listOf(100L, 800L), requests)
        assertEquals(listOf(700L), delays)
    }

    @Test
    fun validIdrBeforeOrAfterSurfaceAttachSuppressesRedundantRequests() {
        recovery.onQueued(true)
        recovery.awaitReference()
        assertTrue(requests.isEmpty())
        recovery.reset()
        recovery.awaitReference()
        recovery.onQueued(true)
        now += 700L
        recovery.onRetry()
        assertEquals(listOf(100L), requests)
        assertEquals(1, cancellations)
    }
}
