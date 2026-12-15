import AVFoundation
import Foundation

// Regression test for Issue #53:
// Verifies that `VideoDecoderRecoveryState` and `VideoDisplayRenderer`:
// 1. Flush and request an IDR keyframe whenever `requiresFlushToResumeDecoding` or `.failed` occurs;
// 2. Drop in-flight non-keyframe P-frames after a flush so they cannot re-corrupt the hardware decoder;
// 3. Resume immediately (`DisplayImmediately = true`) as soon as the fresh IDR keyframe arrives;
// 4. Proactively request a fresh keyframe on Dock wake / deminiaturize / unocclusion after background idle.

struct EncodedVideoPacket: Sendable {
    let codec: UInt8
    let flags: UInt8
    let windowID: UInt32
    let timestampUS: UInt64
    let width: UInt16
    let height: UInt16
    let data: Data
}

@main
struct VideoDecoderRecoveryTests {
    static func testStateMachineTransitions() {
        var state = VideoDecoderRecoveryState()
        precondition(state.awaitingKeyframeAfterFlush == true)

        // 1. Before the initial IDR arrives, stray P-frames must be dropped and trigger a keyframe request
        let strayP = state.evaluateIncomingFrame(
            isKeyframe: false,
            isFirstScheduledFrame: true,
            rendererFailed: false,
            requiresFlushToResume: false,
            shouldFlushForBacklog: false
        )
        precondition(strayP == .dropAndRequestKeyframe(flushFirst: false))
        precondition(state.awaitingKeyframeAfterFlush == true)

        // 2. First IDR arrives -> enqueued with `displayImmediately = true`, exits awaiting state
        let firstIDR = state.evaluateIncomingFrame(
            isKeyframe: true,
            isFirstScheduledFrame: true,
            rendererFailed: false,
            requiresFlushToResume: false,
            shouldFlushForBacklog: false
        )
        precondition(firstIDR == .enqueue(flushFirst: false, displayImmediately: true))
        precondition(state.awaitingKeyframeAfterFlush == false)

        // 3. Normal healthy P-frames flow smoothly without flushing or forcing immediate display
        let normalP = state.evaluateIncomingFrame(
            isKeyframe: false,
            isFirstScheduledFrame: false,
            rendererFailed: false,
            requiresFlushToResume: false,
            shouldFlushForBacklog: false
        )
        precondition(normalP == .enqueue(flushFirst: false, displayImmediately: false))

        // 4. macOS sets `requiresFlushToResumeDecoding = true` after App Nap / background stall (while status != .failed!)
        //    Incoming P-frame from user click MUST flush the renderer, drop the broken P-frame, and request an IDR!
        let brokenAfterNapP = state.evaluateIncomingFrame(
            isKeyframe: false,
            isFirstScheduledFrame: false,
            rendererFailed: false,
            requiresFlushToResume: true,
            shouldFlushForBacklog: false
        )
        precondition(brokenAfterNapP == .dropAndRequestKeyframe(flushFirst: true))
        precondition(state.awaitingKeyframeAfterFlush == true)

        // 5. Subsequent in-flight P-frames arriving after the flush (where `requiresFlushToResume` is now false again)
        //    MUST STILL be dropped until the requested IDR arrives!
        let inFlightStaleP = state.evaluateIncomingFrame(
            isKeyframe: false,
            isFirstScheduledFrame: false,
            rendererFailed: false,
            requiresFlushToResume: false,
            shouldFlushForBacklog: false
        )
        precondition(inFlightStaleP == .dropAndRequestKeyframe(flushFirst: false))
        precondition(state.awaitingKeyframeAfterFlush == true)

        // 6. Fresh recovery IDR arrives -> enqueued with `displayImmediately = true` so the frozen frame updates at once!
        let recoveryIDR = state.evaluateIncomingFrame(
            isKeyframe: true,
            isFirstScheduledFrame: false,
            rendererFailed: false,
            requiresFlushToResume: false,
            shouldFlushForBacklog: false
        )
        precondition(recoveryIDR == .enqueue(flushFirst: false, displayImmediately: true))
        precondition(state.awaitingKeyframeAfterFlush == false)
    }

    static func testWakeRefreshPolicy() {
        // Unhealthy renderer always flushes + requests keyframe regardless of idle duration
        let brokenWake = VideoDecoderRecoveryState.shouldRequestKeyframeOnWake(
            rendererFailed: false,
            requiresFlushToResume: true,
            lastFrameArrivalAt: 100.0,
            now: 100.1,
            idleThresholdSec: 1.2
        )
        precondition(brokenWake.needsFlush == true && brokenWake.requestKeyframe == true)

        // Deminiaturizing from Dock (`idleThresholdSec = 0`) always requests a fresh keyframe without destructive flush
        let deminiWake = VideoDecoderRecoveryState.shouldRequestKeyframeOnWake(
            rendererFailed: false,
            requiresFlushToResume: false,
            lastFrameArrivalAt: 100.0,
            now: 100.2,
            idleThresholdSec: 0
        )
        precondition(deminiWake.needsFlush == false && deminiWake.requestKeyframe == true)

        // Quick Cmd+Tab (< 1.2s since last frame) on a healthy stream avoids redundant keyframe requests
        let quickFocus = VideoDecoderRecoveryState.shouldRequestKeyframeOnWake(
            rendererFailed: false,
            requiresFlushToResume: false,
            lastFrameArrivalAt: 100.0,
            now: 100.4,
            idleThresholdSec: 1.2
        )
        precondition(quickFocus.needsFlush == false && quickFocus.requestKeyframe == false)

        // Backgrounded for 108s (exact Issue #53 scenario) -> requests fresh keyframe immediately on wake
        let longIdleWake = VideoDecoderRecoveryState.shouldRequestKeyframeOnWake(
            rendererFailed: false,
            requiresFlushToResume: false,
            lastFrameArrivalAt: 100.0,
            now: 208.0,
            idleThresholdSec: 1.2
        )
        precondition(longIdleWake.needsFlush == false && longIdleWake.requestKeyframe == true)
    }

    static func testLiveRendererWakeAndFlushCallbacks() {
        let renderer = VideoDisplayRenderer()
        let sema = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var keyframeRequests = 0
        renderer.onRequestKeyframe = {
            keyframeRequests += 1
            sema.signal()
        }

        // Deminiaturize wake (`idleThresholdSec = 0`) must fire `onRequestKeyframe` promptly
        renderer.refreshAfterWindowWake(idleThresholdSec: 0)
        precondition(
            sema.wait(timeout: .now() + .seconds(2)) == .success,
            "Expected refreshAfterWindowWake(idleThresholdSec: 0) to request an IDR keyframe"
        )
        precondition(keyframeRequests == 1)

        // Explicit flushAndRequestKeyframe forces an immediate keyframe request even within the 350ms debounce window
        renderer.flushAndRequestKeyframe()
        precondition(
            sema.wait(timeout: .now() + .seconds(2)) == .success,
            "Expected flushAndRequestKeyframe() to bypass debounce and request an IDR keyframe"
        )
        precondition(keyframeRequests == 2)
    }

    static func main() {
        testStateMachineTransitions()
        testWakeRefreshPolicy()
        testLiveRendererWakeAndFlushCallbacks()
        print("VideoDecoderRecoveryTests (#53): all assertions passed!")
    }
}
