import AppKit
import Foundation

// Regression test for Issue #57 pre-paste clipboard catch-up, multi-session isolation,
// local invitation-code exclusion, FileDrop pre-paste exclusion, and re-copy after remote overwrite.
//
// Compile & run:
//   swiftc -swift-version 6 -parse-as-library \
//     apps/macos/Sources/OpenUUApp/Shared/ClipboardSyncManager.swift \
//     apps/macos/Tests/InputAndClipboardPasteTests.swift \
//     -o target/test-clipboard-prepaste && target/test-clipboard-prepaste

enum L10n {
    static func t(_ key: String) -> String { key }
    static func f(_ key: String, _ args: CVarArg...) -> String { key }
}

final class OpenUUBridge: @unchecked Sendable {
    var sentTexts: [(hash: String, text: String)] = []
    var sentImages: [(hash: String, mime: String, bytes: Int)] = []

    func sendClipboardText(hash: String, text: String) {
        sentTexts.append((hash, text))
    }

    func sendClipboardImage(hash: String, mimeType: String, data: Data) {
        sentImages.append((hash, mimeType, data.count))
    }
}

private func check(_ condition: @autoclosure () -> Bool, _ message: String, file: StaticString = #file, line: UInt = #line) {
    if !condition() {
        fputs("FAIL [\(file):\(line)]: \(message)\n", stderr)
        exit(1)
    }
}

@main
struct InputAndClipboardPasteTests {
    @MainActor
    static func main() {
        let pb = NSPasteboard.withUniqueName()
        defer { pb.releaseGlobally() }

        let mgr = ClipboardSyncManager(pasteboard: pb)
        var broadcasts: [String] = []
        mgr.onSendText = { _, text in broadcasts.append(text) }

        // 1. Copy text BEFORE connecting (`start()`), then connect two peers A and B.
        pb.clearContents()
        pb.setString("before-connect-B", forType: .string)

        let peerA = OpenUUBridge()
        let peerB = OpenUUBridge()
        mgr.start()
        mgr.resetPeerState(peerA)
        mgr.resetPeerState(peerB)

        // Normal poll must NOT broadcast pre-connection clipboard automatically.
        check(!mgr.syncNowIfChanged(), "poll without target must ignore pre-connection clipboard")
        check(broadcasts.isEmpty && peerA.sentTexts.isEmpty && peerB.sentTexts.isEmpty, "nothing sent on background poll")

        // Pressing Paste in peerA pushes ONLY to peerA (unicast), not peerB or broadcast.
        check(mgr.syncNowIfChanged(target: peerA), "first paste in peerA pushes pre-connection text")
        check(peerA.sentTexts.map(\.text) == ["before-connect-B"], "peerA received pre-connection text")
        check(peerB.sentTexts.isEmpty && broadcasts.isEmpty, "peerB untouched by paste in peerA")

        // Second Paste in peerA does NOT redundantly push again (also protects remote right-click copy!).
        check(!mgr.syncNowIfChanged(target: peerA), "second paste in peerA does not re-push")
        check(peerA.sentTexts.count == 1, "peerA count stays 1")

        // Switching to peerB and pressing Paste pushes to peerB independently.
        check(mgr.syncNowIfChanged(target: peerB), "first paste in peerB pushes pre-connection text")
        check(peerB.sentTexts.map(\.text) == ["before-connect-B"], "peerB received pre-connection text")

        // 2. PeerA sends remote text "from-mac", then user re-copies "before-connect-B" (already in recentHashSet!) and pastes in peerA.
        mgr.applyRemoteClipboard(
            hash: "remote-hash-1",
            clipKind: 0,
            text: "from-mac",
            mimeType: "text/plain",
            imageBase64: nil,
            sourceBridge: peerA
        )
        check(pb.string(forType: .string) == "from-mac", "remote text applied to pasteboard")
        check(!mgr.syncNowIfChanged(target: peerA), "pasting back into peerA right after peerA sent it does not echo")

        pb.clearContents()
        pb.setString("before-connect-B", forType: .string)
        // Background poll skips because "before-connect-B" is in recentHashSet, advancing lastObservedChangeCount;
        // explicit paste into peerA still detects peerA currently holds "from-mac" and pushes "before-connect-B"!
        _ = mgr.syncNowIfChanged()
        check(mgr.syncNowIfChanged(target: peerA), "explicit paste re-pushes text after remote overwrote peerA's clipboard")
        check(peerA.sentTexts.map(\.text) == ["before-connect-B", "before-connect-B"], "peerA received re-copied text")

        // 3. Local invitation / device code (`ignoreCurrentPasteboardChange`) must NEVER be pushed on paste.
        let peerC = OpenUUBridge()
        pb.clearContents()
        pb.setString("SECRET-INVITE-CODE", forType: .string)
        mgr.ignoreCurrentPasteboardChange()
        mgr.resetPeerState(peerC)
        check(!mgr.syncNowIfChanged(target: peerC), "ignored local invite code must not leak on paste")
        check(peerC.sentTexts.isEmpty, "peerC received nothing for ignored invite code")

        // 4. Pre-connection FileDrop must NOT trigger file transfer on paste.
        mgr.stop()
        let tmpFile = FileManager.default.temporaryDirectory.appendingPathComponent("openuu-test-\(UUID().uuidString).txt")
        FileManager.default.createFile(atPath: tmpFile.path, contents: Data("file-body".utf8))
        defer { try? FileManager.default.removeItem(at: tmpFile) }

        var sentFilesCount = 0
        mgr.onSendFiles = { _ in sentFilesCount += 1 }
        pb.clearContents()
        pb.writeObjects([tmpFile as NSURL])

        let peerD = OpenUUBridge()
        mgr.start()
        mgr.resetPeerState(peerD)
        check(!mgr.syncNowIfChanged(target: peerD), "pre-connection FileDrop must not push on paste shortcut")
        check(sentFilesCount == 0, "no file transfer triggered by paste shortcut")

        mgr.stop()
        print("PASS InputAndClipboardPasteTests")
    }
}
