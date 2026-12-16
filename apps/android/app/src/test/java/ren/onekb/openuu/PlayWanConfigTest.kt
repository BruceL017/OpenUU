package ren.onekb.openuu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class PlayWanConfigTest {
    @Test
    fun preservesVerifiedSelfHostedServersAndFallbackPreference() {
        val saved = WanConfig(
            coordUrl = "https://coord.example.org:8443/api",
            relayUrl = "https://relay1.example.org, https://relay2.example.org:8443",
            relayAuthToken = "custom",
            enablePublicFallback = false,
            allowInsecureTls = true,
            allowCrossSubnetLan = true
        )
        assertEquals(saved.copy(allowInsecureTls = false), saved.forPlay())
        assertEquals(saved.forPlay(), saved.forPlay().forPlay())
    }

    @Test
    fun rejectsMixedRelayListsWithoutMovingCredentialsToAnotherServer() {
        for (bad in listOf("http://legacy.example.org", "https://user@relay.example.org", "https://", "unknown")) {
            val migrated = WanConfig(
                relayUrl = "https://relay.example.org; $bad",
                relayAuthToken = "private-token",
                allowInsecureTls = true
            ).forPlay()
            assertEquals(OpenUUConstants.DEFAULT_RELAY_URL, migrated.relayUrl)
            assertEquals("", migrated.relayAuthToken)
            assertFalse(migrated.allowInsecureTls)
        }
    }

    @Test
    fun replacingInsecureCoordinationServerDoesNotChangeSecureRelay() {
        val saved = WanConfig(
            coordUrl = "http://coord.example.org",
            relayUrl = "https://relay.example.org",
            relayAuthToken = "custom"
        )
        assertEquals(saved.copy(coordUrl = OpenUUConstants.DEFAULT_COORD_URL), saved.forPlay())
    }
}
