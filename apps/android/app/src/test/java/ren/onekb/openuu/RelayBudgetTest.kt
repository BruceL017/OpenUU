package ren.onekb.openuu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RelayBudgetTest {
    private val high = StreamQualityPreset.HIGH.resolveForLink("wan_relay", 60)
    private val medium = ControlEvent.RelayBudget(1600, 25, 3200)
    private val lockedClient = ControlEvent.StreamQuality(5, 2560, 60, 8500, false)

    @Test
    fun lockedRequestIsPersistentAndIndependentOfLinkAndRtt() {
        val locked = StreamQualityPreset.LOCKED
        assertEquals(locked, StreamQualityPreset.fromModeCode(5))
        assertEquals(locked, StreamQualityPreset.fromPref("locked"))
        assertEquals(StreamQualityPreset.AUTO, StreamQualityPreset.fromModeCode(6))
        assertEquals(StreamQualityPreset.HIGH, StreamQualityPreset.fromPref("high"))
        for (path in listOf("lan", "wan_direct", "wan_relay")) {
            assertEquals(ResolvedStreamQuality(5, 2560, 60, 8500, false), locked.resolveForLink(path, 500, high))
        }
    }

    @Test
    fun lockedClientKeepsDetailAcrossBudgetsCongestionAndMigration() {
        val net = HostCongestion()
        fun stream() = net.state.resolve(StreamQualityPreset.AUTO, lockedClient, 480)
        val weak = ControlEvent.RelayBudget(480, 6, 175)
        assertEquals(2560, stream().maxLongEdge)
        net.setLinkMode("wan_relay")
        net.setBudget(weak)
        assertEquals(ResolvedStreamQuality(5, 2560, 6, 175, false), stream())
        net.setLinkMode("wan_direct")
        assertEquals(8500, stream().maxBitrateKbps)
        assertTrue(net.setBudget(medium, locked = true))
        assertEquals(ResolvedStreamQuality(5, 2560, 25, 3200, false), stream())
        assertTrue(net.setBudget(ControlEvent.RelayBudget(0, 0, 0), locked = true))
        net.record(1, 100L)
        net.record(1, 1100L)
        assertEquals(2560, stream().maxLongEdge)
        assertTrue(stream().maxFps < 60)
        assertTrue(stream().maxBitrateKbps < 8500)
        net.setLinkMode("lan")
        assertEquals(ResolvedStreamQuality(5, 2560, 60, 8500, false), stream())
    }

    @Test
    fun lockHonorsManualCapsAndCanBeReleasedWithoutReconnecting() {
        val net = HostCongestion()
        net.setLinkMode("wan_direct")
        // Budget can arrive before the control packet.
        net.setBudget(medium)
        assertEquals(3200, net.state.resolve(StreamQualityPreset.AUTO, lockedClient, 65).maxBitrateKbps)
        net.setLinkMode("wan_relay")
        net.setBudget(ControlEvent.RelayBudget(480, 6, 175))
        val auto = ControlEvent.StreamQuality(0, 1280, 18, 1300, true)
        assertEquals(2560, net.state.resolve(StreamQualityPreset.LOCKED, auto, 500).maxLongEdge)
        assertEquals(1280, net.state.resolve(StreamQualityPreset.SMOOTH, lockedClient, 500).maxLongEdge)
        val limited = lockedClient.copy(maxLongEdge = 1600, maxFps = 4, hevcUnsupported = true)
        assertEquals(
            ResolvedStreamQuality(5, 1600, 4, 175, false),
            net.state.resolve(StreamQualityPreset.BALANCED, limited, 500)
        )
        val original = lockedClient.copy(qualityMode = 1)
        assertEquals(480, net.state.resolve(StreamQualityPreset.AUTO, original, 500).maxLongEdge)
        assertEquals(480, net.state.resolve(StreamQualityPreset.AUTO, auto, 500).maxLongEdge)
    }

    @Test
    fun lockSpendsTheBitrateOnFewerFramesForLargerScreens() {
        assertEquals(1, lockedFrameRate(2560, 1440, 100_000, 60))
        assertEquals(16, lockedFrameRate(2560, 1440, 5_000_000, 60))
        assertEquals(30, lockedFrameRate(1080, 1920, 5_000_000, 60))
        assertEquals(6, lockedFrameRate(1920, 1080, 5_000_000, 6))
        assertEquals(60, lockedFrameRate(960, 540, 8_500_000, 60))
    }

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
