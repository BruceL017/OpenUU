package ren.onekb.openuu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RelayBudgetTest {
    private val high = StreamQualityPreset.HIGH.resolveForLink("wan_relay", 60)
    private val medium = ControlEvent.RelayBudget(1600, 25, 3200)

    @Test
    fun relayLimitsManualQualityWithoutChangingTheOriginal() {
        assertEquals(ResolvedStreamQuality(1, 1600, 25, 3200, false), medium.limit("wan_relay", high))
        assertEquals(ResolvedStreamQuality(1, 2560, 60, 8500, false), high)
        assertEquals(high, medium.limit("wan_direct", high))
        assertEquals(high, medium.limit("lan", high))
        assertEquals(high, ControlEvent.RelayBudget(0, 0, 0).limit("wan_relay", high))
    }

    @Test
    fun respectsLowerClientLimitsAndAllowsFifteenFps() {
        val low = StreamQualityPreset.LOW.resolveForLink("wan_relay", 60)
        assertEquals(low, medium.limit("wan_relay", low))
        val weak = ControlEvent.RelayBudget(960, 15, 500)
        assertEquals(ResolvedStreamQuality(4, 960, 15, 500, true), weak.limit("relay", low))
        val client = low.copy(maxBitrateKbps = 450)
        assertEquals(client.copy(maxFps = 15), weak.limit("wan_relay", client))
    }

    @Test
    fun twoWindowsRecoverIndependentlyAndShareOneQualityStep() {
        val net = HostCongestion()
        val first = net.record(11, 100L)
        val other = net.record(22, 100L)
        assertTrue(first.requestKeyframe && first.lowerQuality)
        assertTrue(other.requestKeyframe)
        assertFalse(other.lowerQuality)
        assertFalse(net.record(11, 110L).requestKeyframe)
        assertFalse(net.record(22, 115L).requestKeyframe)
        assertEquals(1, net.state.level)
        assertTrue(net.record(11, 1000L).requestKeyframe)
        assertEquals(2, net.state.level)
        assertFalse(net.decay(2000L))
        assertTrue(net.decay(9000L))
        assertEquals(1, net.state.level)
    }

    @Test
    fun relayBudgetReplacesLocalBackoffButBothWindowsStillRecover() {
        val net = HostCongestion()
        net.setLinkMode("wan_relay")
        assertTrue(net.record(11, 100L).lowerQuality)
        assertTrue(net.setBudget(medium))
        assertFalse(net.setBudget(medium))
        net.setLinkMode("wan_relay") // repeated RTT sample
        assertEquals(medium, net.state.budget)
        for (id in listOf(11, 22)) {
            val action = net.record(id, 1600L)
            assertTrue(action.requestKeyframe)
            assertFalse(action.lowerQuality)
        }
        assertEquals(0, net.state.level)
        assertFalse(net.decay(10_000L))
        assertTrue(net.setBudget(ControlEvent.RelayBudget(0, 0, 0)))
        assertTrue(net.record(11, 11_000L).lowerQuality)
    }

    @Test
    fun directMigrationAndClientReplacementClearPreviousLimits() {
        val net = HostCongestion()
        net.setLinkMode("wan_relay")
        net.setBudget(medium)
        net.record(22, 100L)
        net.setLinkMode("wan_direct")
        assertNull(net.state.budget)
        assertFalse(net.setBudget(medium))
        assertEquals(0, net.state.level)
        assertTrue(net.record(22, 105L).requestKeyframe)
        net.setLinkMode("wan_relay")
        assertNull(net.state.budget)
        assertTrue(net.setBudget(medium))
        net.record(11, 110L)
        net.reset()
        assertEquals(HostCongestion.State(), net.state)
        net.setLinkMode("wan_relay")
        assertTrue(net.setBudget(medium))
        assertTrue(net.record(11, 115L).requestKeyframe)
        assertEquals(medium, net.state.budget)
    }

    @Test
    fun autoKeepsAStableTierAcrossShortRttFluctuations() {
        val auto = StreamQualityPreset.AUTO
        val fast = auto.resolveForLink("wan_direct", 50)
        val normal = auto.resolveForLink("wan_direct", 80)
        assertEquals(fast, auto.resolveForLink("wan_direct", 67, fast))
        assertEquals(normal, auto.resolveForLink("wan_direct", 55, normal))
        assertEquals(normal, auto.resolveForLink("wan_direct", 80, fast))
        val relay = auto.resolveForLink("wan_relay", 155)
        assertEquals(relay, auto.resolveForLink("wan_relay", 168, relay))
        assertEquals(1300, auto.resolveForLink("wan_relay", 285, relay).maxBitrateKbps)
        assertEquals(high, StreamQualityPreset.HIGH.resolveForLink("wan_relay", 300, relay))
    }
}
