import SwiftUI

@main
enum SessionLinkTests {
    @MainActor
    static func main() {
        AppLanguageManager.shared.applyExternalLanguage("zh-Hans")
        let direct = SessionLink(tier: .wanDirect, transport: "tailscale", rtt: 11)
        let relay = SessionLink(tier: .wanRelay, transport: "iroh", rtt: 380)
        let pending = SessionLink(tier: .wanRelay, transport: "tailscale_pending")
        precondition(direct.badge == "Tailscale 直连 · 11ms" && direct.color == .green)
        precondition(relay.badge == "OpenUU 中继 · 380ms" && relay.color == .orange)
        precondition(pending.badge == "Tailscale 确认中" && pending.color == .secondary)
        precondition(SessionLink(tier: .wanRelay, transport: "tailscale").badge == "Tailscale 中继")
        precondition(SessionLink(tier: .wanDirect, transport: "iroh").badge == "Iroh 直连")
        precondition(SessionLink(tier: .wanDirect, transport: "webrtc").badge == "WebRTC 直连")
        precondition(SessionLink(tier: .lan, transport: "iroh").badge == "局域网直连")
        precondition(SessionLink(tier: .wanDirect, transport: "quic").badge == "P2P 直连")
        precondition(SessionLink(tier: .wanRelay, transport: nil).badge == "中继保底")
        precondition(SessionLink(tier: .wanDirect, transport: "future").badge == "P2P 直连")
        AppLanguageManager.shared.applyExternalLanguage("zh-Hant")
        precondition(direct.badge == "Tailscale 直連 · 11ms" && relay.label == "OpenUU 中繼")
        AppLanguageManager.shared.applyExternalLanguage("en")
        precondition(direct.badge == "Tailscale Direct · 11ms" && relay.label == "OpenUU Relay")
        print("Session link labels, colors, RTT and language changes passed")
    }
}
