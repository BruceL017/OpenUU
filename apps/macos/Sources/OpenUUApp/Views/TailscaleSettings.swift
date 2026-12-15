import AppKit
import SwiftUI

struct TailscaleSettings: View {
    @ObservedObject var state: AppState
    @ObservedObject var provider: TailscaleProvider
    @State private var confirmRemoval = false

    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Picker(L10n.t("ts.source"), selection: Binding(
                        get: { provider.mode }, set: { provider.select($0) }
                    )) {
                        Text(L10n.t("ts.off")).tag(TailscaleProvider.Mode.off)
                        Text(L10n.t("ts.system")).tag(TailscaleProvider.Mode.system)
                        if provider.manifest != nil {
                            Text(L10n.t("ts.plugin")).tag(TailscaleProvider.Mode.plugin)
                                .disabled(!provider.installed)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(maxWidth: 350)
                    Spacer()
                    if provider.mode != .off {
                        Circle().fill(provider.state == "ready" ? Color.green : Color.orange)
                            .frame(width: 7, height: 7)
                        Text(L10n.t("ts." + provider.state)).font(.caption)
                        if !provider.ip.isEmpty {
                            Text(provider.ip).monospacedDigit().textSelection(.enabled)
                        }
                    }
                }
                if provider.mode == .off {
                    Text(L10n.t(TailscaleProvider.systemCLI == nil ? "ts.intro" : "ts.found"))
                        .foregroundStyle(.secondary)
                } else {
                    HStack {
                        Toggle(L10n.t("ts.only"), isOn: $provider.only).toggleStyle(.checkbox)
                        Spacer()
                        if provider.mode == .system {
                            if provider.state != "ready" {
                                Button(L10n.t("ts.open")) {
                                    NSWorkspace.shared.open(URL(string: "https://tailscale.com/download/mac")!)
                                }
                            }
                            Button(L10n.t("ts.refresh")) { provider.select(.system) }
                        } else if provider.loginStep == .ready || provider.loginStep == .preparing {
                            if provider.openingLogin { ProgressView().controlSize(.small) }
                            Button(L10n.t("ts.login")) {
                                provider.signIn { NSWorkspace.shared.open($0) }
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(provider.openingLogin)
                        } else if provider.state == "ready" {
                            Button(L10n.t("ts.logout")) { provider.logout() }
                        } else if provider.state == "unavailable" || provider.loginStep == .timedOut
                                    || provider.loginStep == .rejected {
                            Button(L10n.t("ts.retry")) { provider.select(.plugin) }
                        }
                    }
                    if provider.loginStep == .preparing {
                        Text(L10n.t(provider.openingLogin ? "ts.loginOpening" : "ts.loginPreparing"))
                            .font(.caption).foregroundStyle(.secondary)
                    } else if provider.loginStep == .timedOut || provider.loginStep == .rejected {
                        Text(L10n.t(provider.loginStep == .timedOut ? "ts.loginTimeout" : "ts.loginRejected"))
                            .font(.caption).foregroundStyle(.orange)
                    }
                    Text(L10n.t(provider.only ? "ts.strictHint" : "ts.autoHint"))
                        .font(.caption).foregroundStyle(.secondary)
                    if !provider.peers.isEmpty {
                        Divider()
                        Text(L10n.t("ts.devices")).font(.caption).foregroundStyle(.secondary)
                        ScrollView {
                            LazyVStack(spacing: 7) {
                                ForEach(provider.peers) { peer in
                                    HStack {
                                        Image(systemName: peer.device.isEmpty ? "desktopcomputer" : "checkmark.shield")
                                        Text(peer.name).lineLimit(1).truncationMode(.middle)
                                        Spacer()
                                        Text(peer.ip).monospacedDigit().textSelection(.enabled)
                                        Text(L10n.t(peer.direct ? "ts.direct" : peer.active ? "ts.relay" :
                                                    peer.online ? "ts.online" : "ts.offline"))
                                            .foregroundStyle(.secondary).font(.caption)
                                        Button(L10n.t("ts.use")) { state.chooseTailscalePeer(peer) }
                                            .controlSize(.small)
                                    }
                                }
                            }
                        }
                        .frame(height: min(148, CGFloat(provider.peers.count) * 30))
                    }
                }
                if let manifest = provider.manifest {
                    Divider()
                    HStack {
                        Text(L10n.t(provider.installed ? "ts.installed" : "ts.optional"))
                            .font(.caption).foregroundStyle(.secondary)
                        Spacer()
                        if provider.busy { ProgressView().controlSize(.small) }
                        if let url = manifest.download, !provider.installed || provider.issue == "verify" {
                            Button(L10n.t("ts.download")) { Task { await provider.install(from: url) } }
                        }
                        if provider.installed {
                            Button(L10n.t("ts.remove")) { confirmRemoval = true }
                        }
                        if !provider.installed || provider.issue == "verify" {
                            Button(L10n.t("ts.import")) {
                                let panel = NSOpenPanel()
                                panel.allowsMultipleSelection = false
                                panel.canChooseDirectories = false
                                if panel.runModal() == .OK, let url = panel.url {
                                    Task { await provider.install(from: url) }
                                }
                            }
                        }
                    }
                    .controlSize(.small)
                    .confirmationDialog(L10n.t("ts.removeHint"), isPresented: $confirmRemoval, titleVisibility: .visible) {
                        Button(L10n.t("ts.remove"), role: .destructive) { provider.uninstall() }
                    }
                }
                if let issue = provider.issue {
                    Text(L10n.t("ts." + issue)).foregroundStyle(.orange).font(.caption)
                }
            }
            .onDisappear { provider.cancelLoginOpen() }
            .disabled(provider.busy)
            .padding(10)
        } label: {
            Label("Tailscale", systemImage: "point.3.connected.trianglepath.dotted")
        }
    }
}

struct TailPeerMenu: View {
    @ObservedObject var provider: TailscaleProvider
    let choose: (TailPeer) -> Void

    var body: some View {
        if !provider.peers.isEmpty {
            Menu {
                ForEach(provider.peers) { peer in
                    Button("\(peer.name) · \(peer.ip)") { choose(peer) }
                }
            } label: {
                Text("Tailscale").font(.caption)
            }
            .menuStyle(.borderlessButton)
            .fixedSize()
        }
    }
}
