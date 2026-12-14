// Run from apps/macos on a Mac. No screen permission or Rust library is needed.
// swiftc -swift-version 6 Sources/OpenUUApp/Host/ScreenCaptureEngine.swift \
//   Sources/OpenUUApp/Shared/{OpenUULogger,Localization}.swift Sources/OpenUUApp/Shared/L10n/*.swift \
//   Tests/RelayStreamPolicyTests.swift -o /tmp/openuu-relay-tests && /tmp/openuu-relay-tests

import Foundation

@main
enum RelayStreamPolicyTests {
    static func checkBudget() {
        let engine = ScreenCaptureEngine()
        let desktop = CGSize(width: 1920, height: 1080)
        func settings() -> (Int, Int, Int, Int) {
            let (w, h) = engine.effectiveEncodeDimensions(for: desktop)
            let fps = engine.effectiveTargetFPS(baseFPS: 60)
            let bps = engine.computeTargetBitrate(width: Int32(w), height: Int32(h), fps: fps)
            return (w, h, fps, bps)
        }

        engine.networkTier = .wanRelay
        engine.linkRTTMs = 300
        engine.relayBudget = RelayStreamBudget(maxLongEdge: 1600, maxFPS: 25, maxBitrateKbps: 2000)
        precondition(settings() == (1600, 900, 25, 2_000_000))
        engine.relayBudget = RelayStreamBudget(maxLongEdge: 1600, maxFPS: 25, maxBitrateKbps: 3200)
        precondition(settings() == (1600, 900, 25, 3_200_000))

        engine.dynamicResolutionEnabled = false
        engine.relayBudget = RelayStreamBudget(maxLongEdge: 960, maxFPS: 15, maxBitrateKbps: 500)
        for mode in StreamQualityMode.allCases {
            engine.clientQuality = ClientStreamQualityConfig(mode: mode)
            let (w, h, fps, bps) = settings()
            precondition(w == 960 && h == 540 && fps == 15 && bps <= 500_000)
        }
        engine.clientQuality = ClientStreamQualityConfig(mode: .high, maxLongEdge: 800, maxFPS: 18, maxBitrateKbps: 420)
        precondition(settings() == (800, 450, 15, 420_000))
        engine.relayBudget = RelayStreamBudget(maxLongEdge: 0, maxFPS: 0, maxBitrateKbps: 0)
        precondition(engine.relayBudget == nil && settings() == (800, 450, 18, 420_000))

        engine.clientQuality = .default
        engine.dynamicResolutionEnabled = true
        engine.linkRTTMs = 20
        engine.relayBudget = RelayStreamBudget(maxLongEdge: 960, maxFPS: 15, maxBitrateKbps: 500)
        engine.networkTier = .wanDirect
        precondition(settings() == (2560, 1440, 45, 5_281_250))
        engine.networkTier = .lan
        precondition(settings() == (3200, 1800, 60, 16_000_000))
    }

    static func main() {
        checkBudget()
        // Every RTT boundary must produce a change, even if only one limit moves.
        for ms: UInt32 in 0...400 {
            let profile = RelayRTTProfile.resolve(ms)
            precondition(profile.maxLongEdge == (ms >= 260 ? 1280 : ms >= 160 ? 1600 : 1920))
            precondition(profile.maxFPS == (ms >= 250 ? 18 : ms >= 160 ? 22 : ms >= 110 ? 26 : 30))
            precondition(profile.maxAutoBitrate == (
                ms >= 260 ? 1_200_000 : ms >= 180 ? 2_500_000 : ms >= 120 ? 5_000_000 : 9_500_000
            ))
        }

        let initial = RelayRTTProfile.resolve(150)
        let severe = RelayRTTProfile.resolve(300, previous: initial)
        precondition(severe.maxLongEdge == 1280 && severe.maxFPS == 18 && severe.maxAutoBitrate == 1_200_000)
        precondition(RelayRTTProfile.resolve(251, previous: severe) == severe)
        precondition(RelayRTTProfile.resolve(230, previous: severe) == RelayRTTProfile.resolve(230))
        let resized = RelayRTTProfile.resolve(161, previous: initial)
        precondition(resized.maxLongEdge == 1600)
        precondition(RelayRTTProfile.resolve(151, previous: resized) == resized)
        precondition(RelayRTTProfile.resolve(145, previous: resized) == initial)

        var relay = CaptureRateControl(isRelay: true)
        precondition(relay.ramp?.rawValue == 2_000_000 && relay.nextDelayMs == 1_500)
        relay.advance()
        precondition(relay.ramp?.rawValue == 5_000_000 && relay.nextDelayMs == 2_000)
        relay.recordCongestion()
        precondition(relay.level == 1 && relay.ramp == .initial && relay.nextDelayMs == 10_000)
        for _ in 0..<4 { relay.recordCongestion() }
        precondition(relay.level == 3)
        for target in [2, 1, 0] {
            precondition(relay.nextDelayMs == 10_000)
            relay.advance()
            precondition(relay.level == target && relay.ramp == .initial)
        }
        precondition(relay.nextDelayMs == 1_500)
        relay.advance()
        precondition(relay.nextDelayMs == 2_000 && relay.ramp == .intermediate)
        relay.advance()
        precondition(relay.ramp == nil && relay.nextDelayMs == nil)
        relay.recordCongestion()
        relay.advance()
        precondition(relay.level == 0 && relay.nextDelayMs == nil)

        var direct = CaptureRateControl(isRelay: false)
        precondition(direct.ramp == nil && direct.nextDelayMs == nil)
        for _ in 0..<3 { direct.recordCongestion() }
        precondition(direct.level == 2 && direct.nextDelayMs == 8_000)
        direct.advance()
        direct.advance()
        precondition(direct.level == 0 && direct.nextDelayMs == nil)
        print("macOS relay stream policy tests passed")
    }
}
