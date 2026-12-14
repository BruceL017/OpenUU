import Foundation

// Standalone regression. Build with the same sources as RelayStreamPolicyTests
// plus HostAudioStreamer.swift and WindowCatalog.swift. No capture, taps or speaker changes.
@main
struct HostAudioStreamerTests {
    // Keep the private queue out of the app's API. The queue itself, not a
    // different queue with the same label, must perform the last release.
    static func queue(of streamer: HostAudioStreamer) -> DispatchQueue {
        guard let queue = Mirror(reflecting: streamer).descendant("audioQueue") as? DispatchQueue else {
            preconditionFailure("HostAudioStreamer queue missing")
        }
        return queue
    }

    static func main() {
        let next = HostAudioStreamer()
        for _ in 0..<100 {
            var owner: HostAudioStreamer? = HostAudioStreamer()
            let audio = queue(of: owner!)

            // A synchronous stop on a different queue drains prior work.
            let drained = DispatchSemaphore(value: 0)
            audio.async { drained.signal() }
            owner?.stopSynchronously()
            precondition(drained.wait(timeout: .now()) == .success)

            audio.sync { [weak observer = owner] in
                // The next session's queue has the same label but must
                // still perform its own teardown.
                next.stopSynchronously()
                owner?.stop()
                owner = nil
                precondition(observer == nil)
            }
            audio.sync {} // Flush pending weak callbacks before reconnecting.
        }
        print("HostAudioStreamer synchronous stop and 100 on-queue releases passed")
    }
}
