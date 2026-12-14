package ren.onekb.openuu

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class RouteOptimizationTest {
    @Test
    fun initialDirectOrLanDoesNotAnnounceAnUpgrade() = runTest {
        val route = RouteOptimization(this)
        for (mode in listOf("", "lan", "wan_direct", "wan_direct")) {
            route.onLinkMode(mode)
            assertNull(route.notice.value)
        }
    }

    @Test
    fun relayUpdatesDoNotRestartTheMinuteOrRepeatTheFailure() = runTest {
        val route = RouteOptimization(this)
        route.onLinkMode("wan_relay")
        assertEquals(RouteNotice.OPTIMIZING, route.notice.value)
        advanceTimeBy(59_999)
        route.onLinkMode("relay")
        assertEquals(RouteNotice.OPTIMIZING, route.notice.value)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(RouteNotice.TIMED_OUT, route.notice.value)
        advanceTimeBy(2_999)
        route.onLinkMode("wan_relay")
        assertEquals(RouteNotice.TIMED_OUT, route.notice.value)
        advanceTimeBy(1)
        runCurrent()
        assertNull(route.notice.value)
        advanceTimeBy(120_000)
        route.onLinkMode("wan_relay")
        assertNull(route.notice.value)
        route.onLinkMode("wan_direct")
        assertEquals(RouteNotice.SUCCEEDED, route.notice.value)
    }

    @Test
    fun upgradeCancelsTimeoutAndShowsSuccessForExactlyThreeSeconds() = runTest {
        val route = RouteOptimization(this)
        route.onLinkMode("wan_relay")
        advanceTimeBy(59_000)
        route.onLinkMode("wan_direct")
        assertEquals(RouteNotice.SUCCEEDED, route.notice.value)
        advanceTimeBy(2_999)
        route.onLinkMode("wan_direct")
        assertEquals(RouteNotice.SUCCEEDED, route.notice.value)
        advanceTimeBy(1)
        runCurrent()
        assertNull(route.notice.value)
    }

    @Test
    fun lateUpgradeReplacesFailureAndNextFallbackRestartsOnlyOnce() = runTest {
        val route = RouteOptimization(this)
        route.onLinkMode("wan_relay")
        advanceTimeBy(61_000)
        assertEquals(RouteNotice.TIMED_OUT, route.notice.value)
        route.onLinkMode("wan_direct")
        advanceTimeBy(2_500)
        assertEquals(RouteNotice.SUCCEEDED, route.notice.value)
        route.onLinkMode("wan_relay")
        advanceTimeBy(3_000)
        assertEquals(RouteNotice.OPTIMIZING, route.notice.value)
    }

    @Test
    fun previousSessionTimersCannotLeakIntoReconnect() = runTest {
        val route = RouteOptimization(this)
        route.onLinkMode("wan_relay")
        advanceTimeBy(59_000)
        route.reset()
        assertNull(route.notice.value)
        route.onLinkMode("wan_relay")
        advanceTimeBy(5_000)
        assertEquals(RouteNotice.OPTIMIZING, route.notice.value)
        route.onLinkMode("lan")
        assertNull(route.notice.value)
        route.onLinkMode("wan_direct")
        assertNull(route.notice.value)
    }
}
