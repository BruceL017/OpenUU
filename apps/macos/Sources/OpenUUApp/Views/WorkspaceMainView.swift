import AppKit
import SwiftUI

private struct MainPanelWindowAccessor: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async { [weak view] in
            MainPanelCoordinator.shared.registerMainPanelWindow(view?.window)
        }
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        if let win = nsView.window {
            MainPanelCoordinator.shared.registerMainPanelWindow(win)
        }
    }
}

struct WorkspaceMainView: View {
    @ObservedObject var state: AppState
    @State private var showingAddDeviceSheet = false
    @State private var editingDevice: ManagedRemoteDevice?

    var body: some View {
        WorkspaceBodyView(
            state: state,
            deviceBook: state.deviceBook,
            showingAddDeviceSheet: $showingAddDeviceSheet,
            editingDevice: $editingDevice
        )
        .background(MainPanelWindowAccessor())
    }
}

private struct WorkspaceBodyView: View {
    @ObservedObject var state: AppState
    @ObservedObject var deviceBook: DeviceBookStore
    @Binding var showingAddDeviceSheet: Bool
    @Binding var editingDevice: ManagedRemoteDevice?

    var body: some View {
        HStack(spacing: 0) {
            sidebarRail

            Divider()

            VStack(spacing: 0) {
                // Top draggable window bar region
                topToolbarHeader
                    .padding(.horizontal, 22)
                    .padding(.top, 14)
                    .padding(.bottom, 10)

                Divider()

                // Active page content
                Group {
                    switch state.selectedTab {
                    case .remoteHome:
                        RemoteControlHomeView(
                            state: state,
                            deviceBook: deviceBook,
                            onAddDevice: { showingAddDeviceSheet = true }
                        )
                    case .deviceList:
                        DeviceBookListView(
                            state: state,
                            deviceBook: deviceBook,
                            onAddDevice: { showingAddDeviceSheet = true },
                            onEditDevice: { dev in editingDevice = dev }
                        )
                    case .linkDiagnostics:
                        LinkDiagnosticsView(
                            state: state,
                            deviceBook: deviceBook,
                            onAddDevice: { showingAddDeviceSheet = true }
                        )
                    case .securityPermissions:
                        SecurityAndPermissionsView(state: state)
                    case .networkLogs:
                        NetworkAndLogsView(state: state)
                    case .generalSettings:
                        GeneralSettingsView(state: state)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)

                Divider()

                bottomStatusBar
            }
            .background(Color(nsColor: .windowBackgroundColor))
        }
        .frame(minWidth: 880, minHeight: 590)
        .ignoresSafeArea(.container, edges: .top)
        .onAppear {
            state.handleMainPanelAppear()
        }
        .sheet(isPresented: $showingAddDeviceSheet) {
            DeviceEditorSheet(
                existing: nil,
                onSave: { alias, target, port, pw, group, fav, notes in
                    state.deviceBook.addOrUpdateDevice(
                        alias: alias,
                        target: target,
                        port: port,
                        savedPassword: pw,
                        groupTag: group,
                        isFavorite: fav,
                        notes: notes
                    )
                    state.probeAllSavedDevicesNow()
                }
            )
        }
        .sheet(item: $editingDevice) { dev in
            DeviceEditorSheet(
                existing: dev,
                onSave: { alias, target, port, pw, group, fav, notes in
                    let saved = state.deviceBook.addOrUpdateDevice(
                        id: dev.id,
                        alias: alias,
                        target: target,
                        port: port,
                        savedPassword: pw,
                        groupTag: group,
                        isFavorite: fav,
                        notes: notes
                    )
                    if let sess = state.sessions[dev.id] {
                        sess.alias = saved.alias
                        sess.target = saved.target
                        sess.port = saved.port
                    }
                    state.probeAllSavedDevicesNow()
                }
            )
        }
        .sheet(isPresented: $state.showingAntiFraudSheet) {
            HostAntiFraudWarningSheet(state: state)
                .interactiveDismissDisabled(true)
        }
        .sheet(isPresented: $state.showingPermissionGuideSheet) {
            HostPermissionGuideSheet(state: state)
        }
        .sheet(isPresented: $state.updater.showingUpdateSheet) {
            SoftwareUpdateSheet(updater: state.updater)
        }
        .sheet(isPresented: $state.communityFeed.showingGroupChatSheet) {
            GroupChatSheet(manager: state.communityFeed)
        }
        .sheet(isPresented: $state.communityFeed.showingAnnouncementsSheet) {
            AnnouncementsSheet(manager: state.communityFeed)
        }
    }

    // MARK: - Left Sidebar Navigation Rail (ToDesk / UU远程 Style)

    private var sidebarRail: some View {
        VStack(alignment: .leading, spacing: 6) {
            // Space for macOS traffic-light buttons
            Spacer().frame(height: 34)

            HStack(spacing: 10) {
                Image(nsImage: IconCompositor.brandMarkIcon)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fit)
                    .frame(width: 36, height: 36)
                    .shadow(color: .black.opacity(0.18), radius: 3, y: 1)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 5) {
                        Text("OpenUU")
                            .font(.system(size: 14.5, weight: .bold))
                        if AppVersion.isBeta {
                            BetaVersionTag(compact: true)
                        } else {
                            Text(AppVersion.display)
                                .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                    }
                    if AppVersion.isBeta {
                        Text(AppVersion.display)
                            .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    if state.updater.hasAvailableUpdate, let rel = state.updater.releaseInfo {
                        Button {
                            state.updater.showingUpdateSheet = true
                        } label: {
                            HStack(spacing: 3) {
                                Image(systemName: "arrow.up.circle.fill")
                                    .font(.system(size: 10))
                                Text(L10n.f("sidebar.new_version_pill", rel.tagName))
                                    .font(.system(size: 10, weight: .semibold))
                            }
                            .foregroundStyle(.orange)
                        }
                        .buttonStyle(.plain)
                    } else {
                        Text(L10n.t("brand.tagline"))
                            .font(.system(size: 10.5))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            .padding(.horizontal, 14)
            .padding(.bottom, 14)

            ForEach(SidebarTab.allCases) { tab in
                if tab == .securityPermissions {
                    Divider()
                        .padding(.horizontal, 16)
                        .padding(.vertical, 4)
                }
                let isSelected = (state.selectedTab == tab)
                Button {
                    state.selectedTab = tab
                } label: {
                    HStack(spacing: 10) {
                        Image(systemName: tab.icon)
                            .font(.system(size: 14, weight: .medium))
                            .frame(width: 20)
                        Text(tab.title)
                            .font(.system(size: 13.5, weight: isSelected ? .semibold : .regular))
                        Spacer()
                        if tab == .deviceList && !deviceBook.devices.isEmpty {
                            let totalCount = deviceBook.devices.count
                            let onlineCount = state.onlineDeviceCount
                            let badgeText = onlineCount > 0
                                ? "\(onlineCount)/\(totalCount)"
                                : "\(totalCount)"
                            Text(badgeText)
                                .font(.system(size: 10.5, weight: .semibold, design: .rounded))
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1.5)
                                .background(
                                    onlineCount > 0
                                        ? Color.green.opacity(0.22)
                                        : Color.secondary.opacity(0.16)
                                )
                                .foregroundStyle(onlineCount > 0 ? .green : .secondary)
                                .clipShape(Capsule())
                                .help(L10n.f("sidebar.devices_badge_tip", onlineCount, totalCount, state.connectedHostCount))
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                    .contentShape(RoundedRectangle(cornerRadius: 8))
                    .background(
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .fill(isSelected ? Color.accentColor.opacity(0.16) : Color.clear)
                    )
                    .foregroundStyle(isSelected ? Color.accentColor : Color.primary)
                }
                .buttonStyle(.plain)
                .padding(.horizontal, 10)
            }

            Spacer()

            // Community Group Chat & Announcements strip
            SidebarCommunityBar(manager: state.communityFeed)

            // Live Global Status Card at bottom of sidebar
            VStack(alignment: .leading, spacing: 7) {
                HStack(spacing: 6) {
                    Circle()
                        .fill(state.isHostRunning ? Color.green : Color.orange.opacity(0.85))
                        .frame(width: 7, height: 7)
                    Text(state.isHostRunning ? L10n.t("sidebar.host_running") : L10n.t("sidebar.host_stopped"))
                        .font(.system(size: 11, weight: .medium))
                    Spacer(minLength: 4)
                    if state.isHostRunning {
                        Button(L10n.t("btn.turn_off")) {
                            state.toggleHostService()
                        }
                        .controlSize(.mini)
                        .buttonStyle(.bordered)
                    } else {
                        Button(L10n.t("btn.turn_on")) {
                            state.toggleHostService()
                        }
                        .controlSize(.mini)
                        .buttonStyle(.borderedProminent)
                    }
                }
                HStack(spacing: 6) {
                    Circle()
                        .fill(state.connectedHostCount > 0 ? Color.blue : Color.gray.opacity(0.5))
                        .frame(width: 7, height: 7)
                    Text(L10n.f("sidebar.concurrent_summary", state.connectedHostCount, state.totalOpenRemoteWindows))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    Spacer()
                }
                if state.connectedHostCount > 0 {
                    Button(L10n.t("sidebar.disconnect_all")) {
                        state.disconnectAllClientSessions()
                    }
                    .controlSize(.mini)
                    .buttonStyle(.bordered)
                    .tint(.red)
                }
            }
            .padding(10)
            .background(Color.primary.opacity(0.045))
            .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .padding(.horizontal, 10)
            .padding(.bottom, 12)
        }
        .frame(width: 198)
        .background(Color(nsColor: .controlBackgroundColor).opacity(0.75))
    }

    private var topToolbarHeader: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(state.selectedTab.title)
                    .font(.system(size: 18, weight: .bold))
                Text(headerSubtitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }
            Spacer()
            if state.selectedTab == .deviceList || state.selectedTab == .remoteHome {
                Button {
                    showingAddDeviceSheet = true
                } label: {
                    Label(L10n.t("btn.add_device"), systemImage: "plus.circle.fill")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
        }
    }

    private var headerSubtitle: String {
        switch state.selectedTab {
        case .remoteHome:
            return L10n.t("tab.remote_home.sub")
        case .deviceList:
            return L10n.t("tab.device_list.sub")
        case .linkDiagnostics:
            return L10n.t("tab.link_diagnostics.sub")
        case .securityPermissions:
            return L10n.t("tab.security_permissions.sub")
        case .networkLogs:
            return L10n.t("tab.network_logs.sub")
        case .generalSettings:
            return L10n.t("tab.general_settings.sub")
        }
    }

    private var bottomStatusBar: some View {
        HStack(spacing: 8) {
            Circle()
                .fill((state.isHostRunning || state.connectedHostCount > 0) ? Color.green : Color.gray)
                .frame(width: 7, height: 7)
            Text(state.statusLog)
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer()
            Button(L10n.t("btn.copy_diag_logs")) {
                state.copyDiagnosticLogs()
            }
            .controlSize(.mini)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 7)
        .background(Color(nsColor: .controlBackgroundColor).opacity(0.5))
    }
}

// ============================================================================
// TAB 1: 远程控制首页 (Dual Hero Cards + Active Multi-Host Dock)
// ============================================================================

struct RemoteControlHomeView: View {
    @ObservedObject var state: AppState
    @ObservedObject var deviceBook: DeviceBookStore
    var onAddDevice: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                // Dual Hero Cards: Left = This Mac (Host), Right = Control Remote Mac (Client)
                HStack(alignment: .top, spacing: 16) {
                    thisDeviceHostCard
                        .frame(maxWidth: .infinity)

                    remoteConnectCard
                        .frame(maxWidth: .infinity)
                }

                // Discovered LAN Devices quick bar
                if !state.discoveredPeers.isEmpty {
                    lanDiscoveryStrip
                }

                // Active Multi-Host Concurrent Control Dock
                if !state.connectedSessions.isEmpty {
                    activeMultiHostDock
                } else if !deviceBook.devices.isEmpty {
                    quickRecentDevicesStrip
                }
            }
            .padding(22)
        }
    }

    private var thisDeviceHostCard: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label(L10n.t("host.card_title"), systemImage: "macwindow.on.rectangle")
                    .font(.system(size: 14.5, weight: .semibold))
                Spacer()
                Button {
                    state.toggleHostService()
                } label: {
                    if state.isHostRunning {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(Color.green)
                                .frame(width: 7, height: 7)
                            Text(L10n.t("host.pill_running"))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(.green)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(Color.green.opacity(0.14))
                        .overlay(
                            Capsule().strokeBorder(Color.green.opacity(0.35), lineWidth: 1)
                        )
                        .clipShape(Capsule())
                    } else {
                        HStack(spacing: 5) {
                            Image(systemName: "power")
                                .font(.system(size: 11, weight: .bold))
                            Text(L10n.t("host.pill_start"))
                                .font(.system(size: 12, weight: .semibold))
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 5)
                        .background(Color.accentColor)
                        .clipShape(Capsule())
                        .shadow(color: Color.accentColor.opacity(0.28), radius: 4, y: 1)
                    }
                }
                .buttonStyle(.plain)
            }

            Divider()

            VStack(alignment: .leading, spacing: 5) {
                Text(L10n.t("host.device_code_label"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                HStack(spacing: 10) {
                    Text(state.myFormattedDeviceCode)
                        .font(.system(size: 25, weight: .bold, design: .monospaced))
                        .foregroundStyle(.primary)
                        .textSelection(.enabled)
                    Button {
                        state.copyMyDeviceCode()
                    } label: {
                        Image(systemName: "doc.on.doc")
                            .help(L10n.t("host.copy_code_help"))
                    }
                    .buttonStyle(.borderless)
                }
            }

            VStack(alignment: .leading, spacing: 5) {
                Text(L10n.t("host.pin_label"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                HStack(spacing: 8) {
                    if state.isHostPasswordRevealed {
                        TextField(L10n.t("host.pin_placeholder"), text: $state.hostPIN)
                            .font(.system(size: 15.5, weight: .semibold, design: .monospaced))
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 184)
                            .disabled(state.isHostRunning)
                            .onChange(of: state.hostPIN) { _, newVal in
                                if newVal.utf8.count > 30 {
                                    state.hostPIN = String(newVal.prefix(30))
                                }
                            }
                    } else {
                        Text(String(repeating: "•", count: min(16, max(6, state.hostPIN.count))))
                            .font(.system(size: 18, weight: .bold, design: .monospaced))
                            .frame(width: 184, alignment: .leading)
                    }

                    Button {
                        state.isHostPasswordRevealed.toggle()
                    } label: {
                        Image(systemName: state.isHostPasswordRevealed ? "eye.slash" : "eye")
                    }
                    .buttonStyle(.borderless)
                    .help(L10n.t("host.toggle_pin_help"))

                    if !state.isHostRunning {
                        Menu {
                            Button(L10n.t("host.pin_custom_edit")) {
                                state.isHostPasswordRevealed = true
                            }
                            Divider()
                            Button(L10n.t("host.pin_refresh_6")) { state.regenerateHostPIN(strong: false) }
                            Button(L10n.t("host.pin_refresh_8")) { state.regenerateHostPIN(strong: true) }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .menuStyle(.borderlessButton)
                        .frame(width: 26)
                        .help(L10n.t("host.pin_change_help"))
                    }
                }
            }

            if state.isHostRunning {
                HStack(spacing: 8) {
                    Button {
                        state.copyInvitationBundle()
                    } label: {
                        Label(L10n.t("host.copy_code_pin"), systemImage: "square.and.arrow.up")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.green)
                    .controlSize(.large)

                    Button {
                        state.copyMyHostTicket()
                    } label: {
                        Label(L10n.t("host.ticket_btn"), systemImage: "link")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.large)
                    .help(L10n.t("host.ticket_help"))

                    Button {
                        state.toggleHostService()
                    } label: {
                        Text(L10n.t("btn.turn_off"))
                    }
                    .buttonStyle(.bordered)
                    .tint(.red)
                    .controlSize(.large)
                    .help(L10n.t("host.stop_help"))
                }
            } else {
                HStack(spacing: 10) {
                    Button {
                        state.requestStartHost()
                    } label: {
                        Label(L10n.t("host.pill_start"), systemImage: "power.circle.fill")
                            .font(.system(size: 13.5, weight: .semibold))
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)

                    Button {
                        state.copyInvitationBundle()
                    } label: {
                        Label(L10n.t("host.copy_invite"), systemImage: "square.and.arrow.up")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.large)
                    .help(L10n.t("host.copy_invite_help"))
                }
            }

            if !state.hasAllHostPermissions {
                Button {
                    state.openPermissionGuide(startHostWhenReady: !state.isHostRunning)
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "exclamationmark.shield.fill")
                            .font(.caption)
                            .foregroundStyle(.orange)
                        Text(L10n.f("host.missing_perm_banner", state.missingHostPermissionSummary))
                            .font(.caption2.weight(.medium))
                            .foregroundStyle(.orange)
                            .lineLimit(1)
                        Spacer(minLength: 0)
                    }
                }
                .buttonStyle(.plain)
            } else {
                HStack(spacing: 6) {
                    Image(systemName: state.isHostRunning ? "checkmark.shield.fill" : "info.circle")
                        .font(.caption)
                        .foregroundStyle(state.isHostRunning ? .green : .secondary)
                    Text(state.isHostRunning ? state.coordStatusText : L10n.t("host.idle_hint"))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    if let link = state.hostLink {
                        Text("· \(link.badge)")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(link.color)
                            .layoutPriority(1)
                    }
                }
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .fill(Color(nsColor: .controlBackgroundColor))
                .shadow(color: .black.opacity(0.05), radius: 6, y: 2)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(
                    state.isHostRunning ? Color.green.opacity(0.42) : Color.primary.opacity(0.08),
                    lineWidth: state.isHostRunning ? 1.4 : 1
                )
        )
    }

    private var remoteConnectCard: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label(L10n.t("client.card_title"), systemImage: "paperplane.fill")
                    .font(.system(size: 14.5, weight: .semibold))
                Spacer()
                TailPeerMenu(provider: state.tailscale, choose: state.chooseTailscalePeer)
                if !deviceBook.devices.isEmpty {
                    Menu {
                        ForEach(deviceBook.devices) { dev in
                            Button("\(dev.alias) (\(dev.formattedTarget))") {
                                let isDirectCustomPort = dev.port != 39481
                                    && !dev.target.contains(":")
                                    && !DeviceCodeFormatter.isDeviceCodeLike(dev.target)
                                    && !dev.target.hasPrefix("openuu://")
                                state.quickConnectTarget = isDirectCustomPort
                                    ? "\(dev.target):\(dev.port)"
                                    : DeviceCodeFormatter.formatInput(dev.target)
                                state.quickConnectPassword = dev.savedPassword
                            }
                        }
                    } label: {
                        Label(L10n.t("client.pick_from_book"), systemImage: "clock.arrow.circlepath")
                            .font(.caption)
                    }
                    .menuStyle(.borderlessButton)
                    .fixedSize()
                }
            }

            Divider()

            VStack(alignment: .leading, spacing: 5) {
                Text(L10n.t("client.target_label"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                SmartTargetTextField(
                    placeholder: L10n.t("client.target_placeholder"),
                    text: $state.quickConnectTarget,
                    fontSize: 14.5,
                    onSubmit: {
                        state.connectFromQuickInput(autoOpenDesktop: false)
                    }
                )
            }

            VStack(alignment: .leading, spacing: 5) {
                Text(L10n.t("client.pw_label"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                HStack(spacing: 6) {
                    Group {
                        if state.isQuickPasswordRevealed {
                            TextField(L10n.t("client.pw_placeholder"), text: $state.quickConnectPassword)
                        } else {
                            SecureField(L10n.t("client.pw_placeholder"), text: $state.quickConnectPassword)
                        }
                    }
                    .font(.system(size: 13.5, design: .monospaced))
                    .textFieldStyle(.roundedBorder)
                    .onSubmit {
                        state.connectFromQuickInput(autoOpenDesktop: false)
                    }

                    Button {
                        state.isQuickPasswordRevealed.toggle()
                    } label: {
                        Image(systemName: state.isQuickPasswordRevealed ? "eye.slash" : "eye")
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                    .help(state.isQuickPasswordRevealed ? L10n.t("client.pw_hide_help") : L10n.t("client.pw_show_help"))
                }
            }

            HStack(spacing: 10) {
                let isQuickConnecting = state.quickStatusSession?.phase.isConnecting == true
                Button {
                    state.connectFromQuickInput(autoOpenDesktop: false)
                } label: {
                    Label(isQuickConnecting ? L10n.t("client.connecting") : L10n.t("client.connect_pick_apps"), systemImage: "macwindow.badge.plus")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(isQuickConnecting)

                Button {
                    state.connectFromQuickInput(autoOpenDesktop: true)
                } label: {
                    Label(L10n.t("client.open_desktop"), systemImage: "display")
                }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .disabled(isQuickConnecting)
                .help(L10n.t("client.open_desktop_help"))
            }

            if let statusSession = state.quickStatusSession {
                QuickConnectStepBanner(
                    session: statusSession,
                    onCancel: {
                        state.disconnectSession(id: statusSession.id)
                    },
                    onDismissError: {
                        statusSession.clearError()
                    }
                )
            }

            Text(L10n.t("client.auto_save_hint"))
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .fill(Color(nsColor: .controlBackgroundColor))
                .shadow(color: .black.opacity(0.05), radius: 6, y: 2)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        )
    }

    private var lanDiscoveryStrip: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label(L10n.t("home.lan_devices"), systemImage: "bolt.horizontal.circle.fill")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
            }
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 10) {
                    ForEach(state.discoveredPeers) { peer in
                        HStack(spacing: 8) {
                            Image(systemName: "desktopcomputer")
                                .foregroundStyle(.green)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(peer.device_name)
                                    .font(.system(size: 12.5, weight: .semibold))
                                Text(peer.preferredIP)
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(.secondary)
                            }
                            Button(L10n.t("btn.connect")) {
                                state.connectDiscoveredPeer(peer, autoOpenDesktop: false)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.mini)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Color(nsColor: .controlBackgroundColor))
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .strokeBorder(Color.green.opacity(0.3), lineWidth: 1)
                        )
                    }
                }
            }
        }
    }

    private var activeMultiHostDock: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(L10n.f("home.active_sessions", state.connectedSessions.count), systemImage: "rectangle.connected.to.line.below")
                    .font(.system(size: 13.5, weight: .bold))
                Spacer()
                Button(L10n.t("home.manage_all_windows")) {
                    state.selectedTab = .deviceList
                }
                .buttonStyle(.link)
                .font(.caption)
            }

            ForEach(state.connectedSessions) { sess in
                ActiveSessionQuickPanel(session: sess, onDisconnect: {
                    state.disconnectSession(id: sess.id)
                })
            }
        }
    }

    private var quickRecentDevicesStrip: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label(L10n.t("home.favorite_devices"), systemImage: "star.circle.fill")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Button(L10n.f("home.manage_all_count", deviceBook.devices.count)) {
                    state.selectedTab = .deviceList
                }
                .buttonStyle(.link)
                .font(.caption)
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 10) {
                    ForEach(deviceBook.devices.prefix(6)) { dev in
                        let presence = deviceBook.presenceByID[dev.id] ?? .offline
                        HStack(spacing: 8) {
                            Circle()
                                .fill(presence.isOnline ? Color.green : Color.gray.opacity(0.45))
                                .frame(width: 8, height: 8)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(dev.alias)
                                    .font(.system(size: 12.5, weight: .semibold))
                                Text(dev.formattedTarget)
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(.secondary)
                            }
                            Button(L10n.t("home.quick_connect")) {
                                state.connectDevice(dev, autoOpenDesktop: false)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.mini)
                            Button(L10n.t("home.desktop_short")) {
                                state.connectDevice(dev, autoOpenDesktop: true)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Color(nsColor: .controlBackgroundColor))
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
                        )
                    }
                }
            }
        }
    }
}

private struct QuickConnectStepBanner: View {
    @ObservedObject var session: RemotePeerSession
    var onCancel: () -> Void
    var onDismissError: () -> Void

    var body: some View {
        if session.phase.isConnecting {
            TimelineView(.periodic(from: .now, by: 1.0)) { context in
                let secs = session.elapsedConnectingSeconds(at: context.date)
                HStack(alignment: .center, spacing: 10) {
                    ProgressView()
                        .controlSize(.small)
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(L10n.f("home.connecting_to", session.alias))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(.orange)
                            if secs > 0 {
                                Text(L10n.f("home.waited_sec", secs))
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Text(session.statusMessage)
                            .font(.system(size: 12))
                            .foregroundStyle(.primary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 4)
                    Button(L10n.t("btn.cancel"), action: onCancel)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 9)
                .background(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .fill(Color.orange.opacity(0.1))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(Color.orange.opacity(0.28), lineWidth: 1)
                )
            }
        } else if let reason = session.phase.errorReason {
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 13))
                    .foregroundStyle(.red)
                    .padding(.top, 1)
                Text(reason)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button(action: onDismissError) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.secondary)
                        .frame(width: 18, height: 18)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 9)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(Color.red.opacity(0.08))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .strokeBorder(Color.red.opacity(0.25), lineWidth: 1)
            )
        }
    }
}

private struct ActiveSessionQuickPanel: View {
    @ObservedObject var session: RemotePeerSession
    var onDisconnect: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                Circle()
                    .fill(session.link?.color ?? .orange)
                    .frame(width: 9, height: 9)
                Text(session.alias)
                    .font(.system(size: 14, weight: .bold))
                if !session.linkBadge.isEmpty {
                    Text(session.linkBadge)
                        .font(.system(size: 11, weight: .semibold))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .background((session.link?.color ?? .secondary).opacity(0.15))
                        .foregroundStyle(session.link?.color ?? .secondary)
                        .clipShape(Capsule())
                }
                Text(L10n.f("session.open_windows_count", session.openWindowCount))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button {
                    session.isAudioMuted.toggle()
                } label: {
                    Label(
                        session.isAudioMuted ? L10n.t("session.audio_muted") : L10n.t("session.remote_audio"),
                        systemImage: session.isAudioMuted ? "speaker.slash.fill" : "speaker.wave.2.fill"
                    )
                }
                .controlSize(.small)
                .help(L10n.t("session.audio_toggle_help"))
                .disabled(!session.phase.isConnected)

                Toggle(L10n.t("session.mute_host_speakers"), isOn: $session.muteHostSpeakers)
                    .toggleStyle(.checkbox)
                    .controlSize(.small)
                    .help(L10n.t("session.mute_host_help"))
                    .disabled(!session.phase.isConnected || session.isAudioMuted)

                Button(L10n.t("session.refresh_apps")) {
                    session.refreshApps()
                }
                .controlSize(.small)
                .disabled(!session.phase.isConnected)
                Button(L10n.t("session.full_desktop")) {
                    session.openFullDesktop()
                }
                .controlSize(.small)
                .disabled(!session.phase.isConnected)
                Button(session.phase.isConnecting ? L10n.t("btn.cancel_connect") : L10n.t("btn.disconnect")) {
                    onDisconnect()
                }
                .controlSize(.small)
                .buttonStyle(.bordered)
                .tint(.red)
            }

            if session.phase.isConnecting {
                TimelineView(.periodic(from: .now, by: 1.0)) { context in
                    let secs = session.elapsedConnectingSeconds(at: context.date)
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text(session.statusMessage)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(.primary)
                        Spacer(minLength: 4)
                        if secs > 0 {
                            Text(L10n.f("home.elapsed_sec", secs))
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(Color.orange.opacity(0.09))
                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            } else if session.remoteApps.isEmpty {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(L10n.t("session.syncing_apps"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            } else if !session.remoteApps.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(session.remoteApps) { app in
                            Button {
                                session.openApp(app)
                            } label: {
                                HStack(spacing: 6) {
                                    if let icon = session.compositedIcons[app.bundle_id] {
                                        Image(nsImage: icon)
                                            .resizable()
                                            .frame(width: 22, height: 22)
                                    } else {
                                        Image(systemName: "app.fill")
                                    }
                                    Text(app.name)
                                        .font(.system(size: 12, weight: .medium))
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(Color.accentColor.opacity(0.1))
                                .clipShape(RoundedRectangle(cornerRadius: 8))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
        .padding(14)
        .background(Color(nsColor: .controlBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.green.opacity(0.32), lineWidth: 1)
        )
    }
}

// ============================================================================
// TAB 2: 设备列表 (Multi-Host Device Book + Concurrent App Launcher)
// ============================================================================

struct DeviceBookListView: View {
    private static let defaultDrawerHeight: CGFloat = 215
    private static let collapsedDrawerHeight: CGFloat = 41
    private static let minTopContentHeight: CGFloat = 100
    private static let resizeHandleHeight: CGFloat = 8

    @ObservedObject var state: AppState
    @ObservedObject var deviceBook: DeviceBookStore
    var onAddDevice: () -> Void
    var onEditDevice: (ManagedRemoteDevice) -> Void

    @State private var searchText: String = ""
    @State private var selectedFilter: String = "__all__"
    @AppStorage("openuu.client.multiHostDrawerHeight") private var drawerHeight: Double = 215
    @AppStorage("openuu.client.multiHostDrawerLastExpandedHeight") private var lastExpandedDrawerHeight: Double = 215
    @State private var dragStartHeight: CGFloat?

    private var filterOptions: [String] {
        var base = ["__all__", "__starred__", "__connected__"]
        let customGroups = Set(deviceBook.devices.map(\.groupTag)).union(DeviceBookStore.defaultGroups)
        for g in DeviceBookStore.defaultGroups where customGroups.contains(g) {
            base.append(g)
        }
        for g in customGroups.sorted() where !base.contains(g) && !g.isEmpty {
            base.append(g)
        }
        return base
    }

    private func filterDisplayTitle(_ key: String) -> String {
        switch key {
        case "__all__": return L10n.t("filter.all")
        case "__starred__": return L10n.t("filter.starred")
        case "__connected__": return L10n.t("filter.connected")
        default: return L10n.displayGroupTag(key)
        }
    }

    private var filteredDevices: [ManagedRemoteDevice] {
        deviceBook.devices.filter { dev in
            let matchesGroup: Bool = switch selectedFilter {
            case "__all__": true
            case "__starred__": dev.isFavorite
            case "__connected__": state.sessions[dev.id]?.phase.isConnected == true
            default: dev.groupTag == selectedFilter
            }
            guard matchesGroup else { return false }
            let q = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if q.isEmpty { return true }
            let qNoSpace = String(q.filter { !$0.isWhitespace })
            return dev.alias.lowercased().contains(q) ||
                   dev.target.lowercased().contains(q) ||
                   dev.target.lowercased().contains(qNoSpace) ||
                   dev.formattedTarget.lowercased().contains(q) ||
                   dev.notes.lowercased().contains(q) ||
                   dev.groupTag.lowercased().contains(q) ||
                   L10n.displayGroupTag(dev.groupTag).lowercased().contains(q)
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            // Search & Group Filter Bar
            HStack(spacing: 10) {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass")
                        .foregroundStyle(.secondary)
                    TextField(L10n.t("devices.search_placeholder"), text: $searchText)
                        .textFieldStyle(.plain)
                        .font(.system(size: 12.5))
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .frame(width: 220)
                .background(Color(nsColor: .controlBackgroundColor))
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.primary.opacity(0.1), lineWidth: 1))

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(filterOptions, id: \.self) { opt in
                            let active = (selectedFilter == opt)
                            Button {
                                selectedFilter = opt
                            } label: {
                                Text(filterDisplayTitle(opt))
                                    .font(.system(size: 12, weight: active ? .semibold : .regular))
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5)
                                    .background(active ? Color.accentColor : Color.primary.opacity(0.06))
                                    .foregroundStyle(active ? Color.white : Color.primary)
                                    .clipShape(Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }

                Spacer()

                Button {
                    state.probeAllSavedDevicesNow()
                } label: {
                    Label(L10n.t("devices.refresh_status"), systemImage: "arrow.clockwise")
                }
                .controlSize(.small)
            }
            .padding(.horizontal, 22)
            .padding(.vertical, 12)

            Divider()

            // Split Region: Device Grid + Resizable Bottom Multi-Host Concurrent App Launcher
            GeometryReader { geo in
                let maxDrawerHeight = max(
                    Self.collapsedDrawerHeight,
                    geo.size.height - Self.minTopContentHeight - Self.resizeHandleHeight
                )
                let effectiveDrawerHeight = min(
                    max(CGFloat(drawerHeight), Self.collapsedDrawerHeight),
                    maxDrawerHeight
                )
                let isCollapsed = effectiveDrawerHeight <= Self.collapsedDrawerHeight + 6

                VStack(spacing: 0) {
                    // Device Grid
                    Group {
                        if filteredDevices.isEmpty {
                            VStack(spacing: 12) {
                                Spacer()
                                Image(systemName: "laptopcomputer.badge.plus")
                                    .font(.system(size: 40))
                                    .foregroundStyle(.secondary.opacity(0.6))
                                Text(deviceBook.devices.isEmpty ? L10n.t("devices.empty_title") : L10n.t("devices.no_match_title"))
                                    .font(.headline)
                                Text(L10n.t("devices.empty_subtitle"))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .multilineTextAlignment(.center)
                                    .frame(maxWidth: 380)
                                Button {
                                    onAddDevice()
                                } label: {
                                    Label(L10n.t("devices.add_first"), systemImage: "plus")
                                }
                                .buttonStyle(.borderedProminent)
                                Spacer()
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                        } else {
                            ScrollView {
                                LazyVGrid(columns: [GridItem(.adaptive(minimum: 285, maximum: 420), spacing: 14)], spacing: 14) {
                                    ForEach(filteredDevices) { dev in
                                        ManagedDeviceCardView(
                                            device: dev,
                                            session: state.sessions[dev.id],
                                            onlineState: deviceBook.presenceByID[dev.id] ?? .offline,
                                            isSelectedSession: state.selectedSessionID == dev.id,
                                            onConnectApps: {
                                                state.connectDevice(dev, autoOpenDesktop: false)
                                            },
                                            onConnectDesktop: {
                                                if let s = state.sessions[dev.id], s.phase.isConnected {
                                                    s.openFullDesktop()
                                                } else {
                                                    state.connectDevice(dev, autoOpenDesktop: true)
                                                }
                                            },
                                            onSelectSession: {
                                                state.selectedSessionID = dev.id
                                            },
                                            onDisconnect: {
                                                state.disconnectSession(id: dev.id)
                                            },
                                            onToggleStar: {
                                                deviceBook.toggleFavorite(id: dev.id)
                                            },
                                            onDiagnose: {
                                                state.openLinkDiagnostics(for: dev)
                                            },
                                            onEdit: {
                                                onEditDevice(dev)
                                            },
                                            onDelete: {
                                                state.deleteManagedDevice(dev)
                                            }
                                        )
                                    }
                                }
                                .padding(20)
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                        }
                    }
                    .clipped()

                    // Bottom Docked Multi-Host Concurrent App Launcher
                    if !state.connectedSessions.isEmpty {
                        DrawerResizeHandle(
                            height: Self.resizeHandleHeight,
                            onDragChanged: { deltaY in
                                let start = dragStartHeight ?? effectiveDrawerHeight
                                if dragStartHeight == nil {
                                    dragStartHeight = start
                                }
                                let updated = min(
                                    max(start - deltaY, Self.collapsedDrawerHeight),
                                    maxDrawerHeight
                                )
                                drawerHeight = Double(updated)
                                if updated > Self.collapsedDrawerHeight + 24 {
                                    lastExpandedDrawerHeight = Double(updated)
                                }
                            },
                            onDragEnded: {
                                dragStartHeight = nil
                            },
                            onDoubleClick: {
                                withAnimation(.easeInOut(duration: 0.18)) {
                                    let target = min(Self.defaultDrawerHeight, maxDrawerHeight)
                                    drawerHeight = Double(target)
                                    lastExpandedDrawerHeight = Double(target)
                                }
                            }
                        )

                        MultiHostAppDrawerView(
                            state: state,
                            isCollapsed: isCollapsed,
                            onToggleCollapse: {
                                withAnimation(.easeInOut(duration: 0.18)) {
                                    if isCollapsed {
                                        let restored = min(
                                            max(CGFloat(lastExpandedDrawerHeight), 140),
                                            maxDrawerHeight
                                        )
                                        drawerHeight = Double(restored)
                                    } else {
                                        lastExpandedDrawerHeight = Double(effectiveDrawerHeight)
                                        drawerHeight = Double(Self.collapsedDrawerHeight)
                                    }
                                }
                            },
                            onHeaderDragChanged: { deltaY in
                                let start = dragStartHeight ?? effectiveDrawerHeight
                                if dragStartHeight == nil {
                                    dragStartHeight = start
                                }
                                let updated = min(
                                    max(start - deltaY, Self.collapsedDrawerHeight),
                                    maxDrawerHeight
                                )
                                drawerHeight = Double(updated)
                                if updated > Self.collapsedDrawerHeight + 24 {
                                    lastExpandedDrawerHeight = Double(updated)
                                }
                            },
                            onHeaderDragEnded: {
                                dragStartHeight = nil
                            }
                        )
                        .frame(height: effectiveDrawerHeight)
                        .clipped()
                    }
                }
            }
        }
    }
}

private struct ManagedDeviceCardView: View {
    let device: ManagedRemoteDevice
    var session: RemotePeerSession?
    let onlineState: DeviceOnlineState
    let isSelectedSession: Bool
    var onConnectApps: () -> Void
    var onConnectDesktop: () -> Void
    var onSelectSession: () -> Void
    var onDisconnect: () -> Void
    var onToggleStar: () -> Void
    var onDiagnose: () -> Void
    var onEdit: () -> Void
    var onDelete: () -> Void

    private var isConnected: Bool { session?.phase.isConnected == true }
    private var isConnecting: Bool { session?.phase.isConnecting == true }

    var body: some View {
        VStack(alignment: .leading, spacing: 11) {
            HStack(alignment: .top, spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(isConnected ? Color.green.opacity(0.16) : Color.accentColor.opacity(0.1))
                        .frame(width: 38, height: 38)
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(isConnected ? Color.green : Color.accentColor)
                }

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(device.alias)
                            .font(.system(size: 14.5, weight: .bold))
                            .lineLimit(1)
                        Text(L10n.displayGroupTag(device.groupTag))
                            .font(.system(size: 10, weight: .medium))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(Color.secondary.opacity(0.14))
                            .clipShape(Capsule())
                    }
                    Text(device.formattedTarget)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }

                Spacer()

                Button {
                    onToggleStar()
                } label: {
                    Image(systemName: device.isFavorite ? "star.fill" : "star")
                        .foregroundStyle(device.isFavorite ? Color.yellow : Color.secondary.opacity(0.5))
                }
                .buttonStyle(.plain)

                Menu {
                    Button {
                        onDiagnose()
                    } label: {
                        Label(L10n.t("devices.menu_diagnose"), systemImage: "waveform.path.ecg")
                    }
                    Divider()
                    Button(L10n.t("devices.menu_edit"), action: onEdit)
                    Button(L10n.t("devices.menu_copy_addr")) {
                        let pb = NSPasteboard.general
                        pb.clearContents()
                        pb.setString(device.target, forType: .string)
                    }
                    Divider()
                    Button(L10n.t("devices.menu_delete"), role: .destructive, action: onDelete)
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .foregroundStyle(.secondary)
                }
                .menuStyle(.borderlessButton)
                .frame(width: 20)
            }

            // Status & Notes row
            HStack(spacing: 6) {
                if isConnected {
                    let color = session?.link?.color ?? Color.secondary
                    Circle().fill(color).frame(width: 7, height: 7)
                    Text(L10n.f("devices.controlling_badge", session?.link?.badge ?? L10n.t("devices.connected")))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(color)
                } else if isConnecting {
                    TimelineView(.periodic(from: .now, by: 1.0)) { context in
                        let secs = session?.elapsedConnectingSeconds(at: context.date) ?? 0
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.mini)
                            Text(session?.statusMessage ?? L10n.t("client.connecting"))
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.orange)
                                .lineLimit(2)
                                .help(session?.statusMessage ?? "")
                            if secs > 0 {
                                Text("(\(secs)s)")
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                } else if let err = session?.phase.errorReason {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 10.5))
                        .foregroundStyle(.red)
                    Text(err)
                        .font(.system(size: 11))
                        .foregroundStyle(.red)
                        .lineLimit(2)
                        .help(err)
                } else {
                    Circle()
                        .fill(onlineState.isOnline ? Color.green : Color.gray.opacity(0.45))
                        .frame(width: 7, height: 7)
                    Text(onlineState.label)
                        .font(.system(size: 11))
                        .foregroundStyle(onlineState.isOnline ? .green : .secondary)
                }
                if !device.savedPassword.isEmpty && !isConnected && !isConnecting && session?.phase.errorReason == nil {
                    Text(L10n.t("devices.saved_pw_tag"))
                        .font(.system(size: 10.5))
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if !device.notes.isEmpty && !isConnecting {
                    Text(device.notes)
                        .font(.system(size: 10.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            // Action Buttons
            HStack(spacing: 8) {
                if isConnected {
                    Button {
                        onSelectSession()
                    } label: {
                        Label(L10n.f("devices.pick_apps_count", session?.remoteApps.count ?? 0), systemImage: "square.grid.2x2")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                    Button(L10n.t("devices.remote_desktop"), action: onConnectDesktop)
                        .buttonStyle(.bordered)
                        .controlSize(.small)

                    Button(L10n.t("btn.disconnect"), action: onDisconnect)
                        .buttonStyle(.bordered)
                        .tint(.red)
                        .controlSize(.small)
                } else if isConnecting {
                    Button(action: onDisconnect) {
                        Label(L10n.t("btn.cancel_connect"), systemImage: "xmark.circle")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .tint(.red)
                    .controlSize(.small)

                    Button(L10n.t("btn.edit"), action: onEdit)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                } else {
                    Button {
                        onConnectApps()
                    } label: {
                        Label(L10n.t("devices.one_click_connect"), systemImage: "bolt.fill")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                    Button {
                        onConnectDesktop()
                    } label: {
                        Label(L10n.t("devices.remote_desktop"), systemImage: "display")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)

                    Button {
                        onDiagnose()
                    } label: {
                        Image(systemName: "waveform.path.ecg")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .help(L10n.t("devices.menu_diagnose"))

                    Button(L10n.t("btn.edit"), action: onEdit)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
            }
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(Color(nsColor: .controlBackgroundColor))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(
                    isConnected
                        ? (isSelectedSession ? Color.accentColor : Color.green.opacity(0.45))
                        : Color.primary.opacity(0.08),
                    lineWidth: isSelectedSession && isConnected ? 1.8 : 1
                )
        )
    }
}

private struct DrawerResizeHandle: View {
    let height: CGFloat
    var onDragChanged: (CGFloat) -> Void
    var onDragEnded: () -> Void
    var onDoubleClick: () -> Void

    @State private var isHovering = false
    @State private var isDragging = false

    private var isActive: Bool { isHovering || isDragging }

    var body: some View {
        ZStack {
            Color(nsColor: .controlBackgroundColor)
                .opacity(isActive ? 0.95 : 0.75)

            VStack(spacing: 0) {
                Rectangle()
                    .fill(isActive ? Color.accentColor.opacity(0.65) : Color(nsColor: .separatorColor))
                    .frame(height: 1)
                Spacer(minLength: 0)
            }

            Capsule()
                .fill(isActive ? Color.accentColor.opacity(0.85) : Color.secondary.opacity(0.35))
                .frame(width: 36, height: 3.5)
        }
        .frame(maxWidth: .infinity)
        .frame(height: height)
        .contentShape(Rectangle())
        .background(VerticalResizeCursorOverlay())
        .onHover { hovering in
            isHovering = hovering
        }
        .onTapGesture(count: 2) {
            onDoubleClick()
        }
        .gesture(
            DragGesture(minimumDistance: 1, coordinateSpace: .global)
                .onChanged { value in
                    isDragging = true
                    NSCursor.resizeUpDown.set()
                    onDragChanged(value.translation.height)
                }
                .onEnded { _ in
                    isDragging = false
                    if !isHovering {
                        NSCursor.arrow.set()
                    }
                    onDragEnded()
                }
        )
        .help(L10n.t("drawer.resize_help"))
    }
}

private struct VerticalResizeCursorOverlay: NSViewRepresentable {
    func makeNSView(context: Context) -> ResizeCursorNSView {
        ResizeCursorNSView()
    }

    func updateNSView(_ nsView: ResizeCursorNSView, context: Context) {
        nsView.window?.invalidateCursorRects(for: nsView)
    }

    final class ResizeCursorNSView: NSView {
        override func hitTest(_ point: NSPoint) -> NSView? {
            nil
        }

        override func resetCursorRects() {
            addCursorRect(bounds, cursor: .resizeUpDown)
        }
    }
}

private struct MultiHostAppDrawerView: View {
    @ObservedObject var state: AppState
    var isCollapsed: Bool = false
    var onToggleCollapse: (() -> Void)?
    var onHeaderDragChanged: ((CGFloat) -> Void)?
    var onHeaderDragEnded: (() -> Void)?

    private var activeSession: RemotePeerSession? {
        if let sel = state.selectedSessionID, let s = state.sessions[sel],
           (s.phase.isConnected || s.phase.isConnecting) {
            return s
        }
        return state.connectedSessions.first
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Multi-Host Switcher Tab Bar
            HStack(spacing: 8) {
                Text(L10n.t("drawer.title"))
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 2)
                    .contentShape(Rectangle())
                    .background(VerticalResizeCursorOverlay())
                    .gesture(
                        DragGesture(minimumDistance: 2, coordinateSpace: .global)
                            .onChanged { value in
                                NSCursor.resizeUpDown.set()
                                onHeaderDragChanged?(value.translation.height)
                            }
                            .onEnded { _ in
                                onHeaderDragEnded?()
                            }
                    )
                    .help(L10n.t("drawer.drag_help"))

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(state.connectedSessions) { sess in
                            let selected = (activeSession?.id == sess.id)
                            Button {
                                state.selectedSessionID = sess.id
                            } label: {
                                HStack(spacing: 5) {
                                    Circle()
                                        .fill(sess.link?.color ?? .orange)
                                        .frame(width: 7, height: 7)
                                    Text(sess.alias)
                                        .font(.system(size: 12, weight: selected ? .bold : .medium))
                                    if !sess.linkBadge.isEmpty {
                                        Text(sess.linkBadge)
                                            .font(.system(size: 10))
                                            .foregroundStyle(selected ? .white.opacity(0.9) : .secondary)
                                    }
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(selected ? Color.accentColor : Color.primary.opacity(0.07))
                                .foregroundStyle(selected ? Color.white : Color.primary)
                                .clipShape(Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }

                Spacer()

                if let active = activeSession, !isCollapsed {
                    Button(L10n.t("drawer.refresh_apps")) {
                        active.refreshApps()
                    }
                    .controlSize(.mini)
                }

                if let onToggleCollapse {
                    Button {
                        onToggleCollapse()
                    } label: {
                        Image(systemName: isCollapsed ? "chevron.up" : "chevron.down")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 22, height: 20)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(isCollapsed ? L10n.t("drawer.expand_help") : L10n.t("drawer.collapse_help"))
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 8)
            .fixedSize(horizontal: false, vertical: true)
            .background(Color(nsColor: .controlBackgroundColor).opacity(0.8))

            if !isCollapsed {
                Divider()

                if let active = activeSession {
                    SessionAppGridContent(session: active)
                        .frame(maxWidth: .infinity, minHeight: 0, maxHeight: .infinity)
                        .clipped()
                }
            }
        }
    }
}

private struct SessionAppGridContent: View {
    @ObservedObject var session: RemotePeerSession

    var body: some View {
        if session.phase.isConnecting {
            HStack(spacing: 10) {
                Spacer()
                ProgressView()
                Text(L10n.f("drawer.connecting", session.alias, session.statusMessage))
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Spacer()
            }
            .frame(maxHeight: .infinity)
        } else if session.remoteApps.isEmpty {
            HStack {
                Spacer()
                Text(L10n.f("drawer.loading_apps", session.alias))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
            }
            .frame(maxHeight: .infinity)
        } else {
            ScrollView {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 220, maximum: 300), spacing: 10)], spacing: 10) {
                    ForEach(session.remoteApps) { app in
                        HStack(spacing: 10) {
                            if let icon = session.compositedIcons[app.bundle_id] {
                                Image(nsImage: icon)
                                    .resizable()
                                    .frame(width: 28, height: 28)
                            } else {
                                Image(systemName: "app.dashed")
                                    .font(.title3)
                            }
                            VStack(alignment: .leading, spacing: 1) {
                                Text(app.name)
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .lineLimit(1)
                                Text(L10n.f("drawer.window_count", Int(app.window_count)))
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button(L10n.t("btn.open")) {
                                session.openApp(app)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.mini)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .background(Color(nsColor: .controlBackgroundColor))
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
                    }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 10)
            }
        }
    }
}

// ============================================================================
// Add / Edit Managed Remote Device Modal Sheet
// ============================================================================

struct DeviceEditorSheet: View {
    let existing: ManagedRemoteDevice?
    var onSave: (_ alias: String, _ target: String, _ port: UInt16, _ password: String, _ group: String, _ isFav: Bool, _ notes: String) -> Void

    @ObservedObject private var lang = AppLanguageManager.shared
    @Environment(\.dismiss) private var dismiss
    @State private var alias: String
    @State private var target: String
    @State private var portText: String
    @State private var savedPassword: String
    @State private var isSavedPasswordRevealed: Bool = false
    @State private var groupTag: String
    @State private var isFavorite: Bool
    @State private var notes: String

    init(
        existing: ManagedRemoteDevice?,
        onSave: @escaping (_ alias: String, _ target: String, _ port: UInt16, _ password: String, _ group: String, _ isFav: Bool, _ notes: String) -> Void
    ) {
        self.existing = existing
        self.onSave = onSave
        _alias = State(initialValue: existing?.alias ?? "")
        _target = State(initialValue: DeviceCodeFormatter.formatInput(existing?.target ?? ""))
        _portText = State(initialValue: "\(existing?.port ?? 39481)")
        _savedPassword = State(initialValue: existing?.savedPassword ?? "")
        _groupTag = State(initialValue: existing?.groupTag ?? "常用")
        _isFavorite = State(initialValue: existing?.isFavorite ?? false)
        _notes = State(initialValue: existing?.notes ?? "")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(existing == nil ? L10n.t("editor.add_title") : L10n.t("editor.edit_title"))
                .font(.system(size: 16, weight: .bold))

            VStack(alignment: .leading, spacing: 6) {
                Text(L10n.t("editor.alias_label"))
                    .font(.caption).foregroundStyle(.secondary)
                TextField(L10n.t("editor.alias_placeholder"), text: $alias)
                    .textFieldStyle(.roundedBorder)
            }

            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.t("editor.target_label"))
                        .font(.caption).foregroundStyle(.secondary)
                    SmartTargetTextField(
                        placeholder: L10n.t("editor.target_placeholder"),
                        text: $target,
                        fontSize: 13
                    )
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.t("editor.port_label"))
                        .font(.caption).foregroundStyle(.secondary)
                    TextField("39481", text: $portText)
                        .font(.system(size: 13, design: .monospaced))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 72)
                }
            }

            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.t("editor.pw_label"))
                        .font(.caption).foregroundStyle(.secondary)
                    HStack(spacing: 6) {
                        Group {
                            if isSavedPasswordRevealed {
                                TextField(L10n.t("editor.pw_placeholder"), text: $savedPassword)
                            } else {
                                SecureField(L10n.t("editor.pw_placeholder"), text: $savedPassword)
                            }
                        }
                        .font(.system(size: 13, design: .monospaced))
                        .textFieldStyle(.roundedBorder)

                        Button {
                            isSavedPasswordRevealed.toggle()
                        } label: {
                            Image(systemName: isSavedPasswordRevealed ? "eye.slash" : "eye")
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.borderless)
                        .help(isSavedPasswordRevealed ? L10n.t("client.pw_hide_help") : L10n.t("client.pw_show_help"))
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.t("editor.group_label"))
                        .font(.caption).foregroundStyle(.secondary)
                    Picker("", selection: $groupTag) {
                        ForEach(DeviceBookStore.defaultGroups, id: \.self) { g in
                            Text(L10n.displayGroupTag(g)).tag(g)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 112)
                }
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(L10n.t("editor.notes_label"))
                    .font(.caption).foregroundStyle(.secondary)
                TextField(L10n.t("editor.notes_placeholder"), text: $notes)
                    .textFieldStyle(.roundedBorder)
            }

            Toggle(L10n.t("editor.favorite_toggle"), isOn: $isFavorite)
                .toggleStyle(.checkbox)

            Divider()

            HStack {
                Spacer()
                Button(L10n.t("btn.cancel")) {
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
                Button(L10n.t("editor.save_btn")) {
                    let p = UInt16(portText) ?? 39481
                    let cleanTarget = DeviceCodeFormatter.sanitizeForUse(target)
                    onSave(alias, cleanTarget, p, savedPassword, groupTag, isFavorite, notes)
                    dismiss()
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(DeviceCodeFormatter.sanitizeForUse(target).isEmpty)
            }
        }
        .padding(22)
        .frame(width: 460)
    }
}

// ============================================================================
// Host Anti-Fraud Security Warning Modal Sheet (3s Mandatory Countdown)
// ============================================================================

private struct HostAntiFraudWarningSheet: View {
    @ObservedObject var state: AppState
    @State private var remainingSeconds: Int = 3
    @State private var dontShowAgain: Bool = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(Color.red.opacity(0.14))
                        .frame(width: 44, height: 44)
                    Image(systemName: "exclamationmark.shield.fill")
                        .font(.system(size: 23, weight: .bold))
                        .foregroundStyle(Color.red)
                }

                VStack(alignment: .leading, spacing: 3) {
                    Text(L10n.t("antifraud.title"))
                        .font(.system(size: 16.5, weight: .bold))
                    Text(L10n.t("antifraud.subtitle"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "megaphone.fill")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Color.red)
                    .padding(.top, 1)
                Text(L10n.t("antifraud.banner"))
                    .font(.system(size: 13.5, weight: .bold))
                    .foregroundStyle(Color.red)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .padding(12)
            .background(Color.red.opacity(0.10))
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(Color.red.opacity(0.32), lineWidth: 1)
            )
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

            VStack(alignment: .leading, spacing: 10) {
                warningItem(
                    icon: "building.columns.fill",
                    title: L10n.t("antifraud.p1_title"),
                    detail: L10n.t("antifraud.p1_detail")
                )

                warningItem(
                    icon: "person.wave.2.fill",
                    title: L10n.t("antifraud.p2_title"),
                    detail: L10n.t("antifraud.p2_detail")
                )

                warningItem(
                    icon: "hand.raised.fill",
                    title: L10n.t("antifraud.p3_title"),
                    detail: L10n.t("antifraud.p3_detail")
                )
            }

            Divider()

            HStack(spacing: 12) {
                Toggle(L10n.t("antifraud.dont_show"), isOn: $dontShowAgain)
                    .toggleStyle(.checkbox)
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)

                Spacer()

                Button(L10n.t("antifraud.abort")) {
                    state.cancelAntiFraudWarning()
                }

                Button {
                    guard remainingSeconds == 0 else { return }
                    state.confirmAntiFraudWarning(dontShowAgain: dontShowAgain)
                } label: {
                    Text(remainingSeconds > 0 ? L10n.f("antifraud.ack_countdown", remainingSeconds) : L10n.t("antifraud.ack"))
                        .font(.system(size: 13, weight: .semibold))
                        .monospacedDigit()
                        .frame(minWidth: 96)
                }
                .buttonStyle(.borderedProminent)
                .disabled(remainingSeconds > 0)
            }
        }
        .padding(22)
        .frame(width: 500)
        .task {
            remainingSeconds = 3
            while remainingSeconds > 0 && !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled else { break }
                remainingSeconds -= 1
            }
        }
    }

    private func warningItem(icon: String, title: String, detail: String) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(.orange)
                .frame(width: 20)
                .padding(.top, 2)

            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                Text(detail)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(nsColor: .controlBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.07), lineWidth: 1)
        )
    }
}

// ============================================================================
// Host System Permissions Check & Onboarding Guide Sheet
// ============================================================================

private struct HostPermissionGuideSheet: View {
    @ObservedObject var state: AppState
    @State private var isChecking = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(Color.accentColor.opacity(0.14))
                        .frame(width: 44, height: 44)
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 22, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                }

                VStack(alignment: .leading, spacing: 3) {
                    Text(L10n.t("perm_sheet.title"))
                        .font(.system(size: 16, weight: .bold))
                    Text(L10n.t("perm_sheet.subtitle"))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            VStack(spacing: 10) {
                permissionCard(
                    granted: state.hasEffectiveScreenRecordingPermission,
                    icon: "rectangle.dashed.badge.record",
                    title: L10n.t("perm_sheet.screen_title"),
                    subtitle: L10n.t("perm_sheet.screen_sub"),
                    actionTitle: L10n.t("perm_sheet.open_settings"),
                    onOpenSettings: {
                        state.openScreenRecordingSettings()
                    }
                )

                permissionCard(
                    granted: state.hasAccessibilityPermission,
                    icon: "cursorarrow.click.2",
                    title: L10n.t("perm_sheet.ax_title"),
                    subtitle: L10n.t("perm_sheet.ax_sub"),
                    actionTitle: L10n.t("perm_sheet.open_settings"),
                    onOpenSettings: {
                        state.openAccessibilitySettings()
                    }
                )
            }

            if !state.permissionCheckFeedback.isEmpty {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(.system(size: 13))
                        .padding(.top, 1)
                    Text(state.permissionCheckFeedback)
                        .font(.system(size: 12))
                        .foregroundStyle(.primary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }
                .padding(10)
                .background(Color.orange.opacity(0.12))
                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            } else {
                HStack(spacing: 6) {
                    Image(systemName: "info.circle")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Text(L10n.t("perm_sheet.tip"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Divider()

            HStack(spacing: 10) {
                Button(L10n.t("btn.cancel")) {
                    state.dismissPermissionGuide()
                }

                if !state.hasEffectiveScreenRecordingPermission && !state.permissionCheckFeedback.isEmpty {
                    Button(L10n.t("perm_sheet.relaunch")) {
                        state.relaunchApplication()
                    }
                    .buttonStyle(.bordered)
                }

                Spacer()

                if !state.hasAllHostPermissions {
                    Button(L10n.t("perm_sheet.open_pending")) {
                        state.openNextMissingPermissionSettings()
                    }
                    .buttonStyle(.bordered)
                }

                Button {
                    isChecking = true
                    Task { @MainActor in
                        await state.recheckPermissionsAndStartIfReady()
                        isChecking = false
                    }
                } label: {
                    HStack(spacing: 6) {
                        if isChecking {
                            ProgressView().controlSize(.small)
                        }
                        Text(state.pendingStartHostAfterPermission ? L10n.t("perm_sheet.start_now") : L10n.t("perm_sheet.recheck"))
                    }
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(22)
        .frame(width: 500)
        .task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled else { break }
                await state.pollPermissionsInGuideSheet(checkScreenCaptureKit: false)
            }
        }
    }

    private func permissionCard(
        granted: Bool,
        icon: String,
        title: String,
        subtitle: String,
        actionTitle: String,
        onOpenSettings: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 12) {
            Image(systemName: granted ? "checkmark.circle.fill" : icon)
                .font(.system(size: 20, weight: .semibold))
                .foregroundStyle(granted ? Color.green : Color.orange)
                .frame(width: 28)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(title)
                        .font(.system(size: 13.5, weight: .semibold))
                    Text(granted ? L10n.t("perm_sheet.granted") : L10n.t("perm_sheet.not_granted"))
                        .font(.system(size: 10.5, weight: .semibold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1.5)
                        .background(granted ? Color.green.opacity(0.16) : Color.orange.opacity(0.16))
                        .foregroundStyle(granted ? Color.green : Color.orange)
                        .clipShape(Capsule())
                }
                Text(subtitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }

            Spacer()

            if granted {
                Image(systemName: "checkmark")
                    .font(.system(size: 12, weight: .bold))
                    .foregroundStyle(.green)
                    .padding(.trailing, 6)
            } else {
                Button(actionTitle, action: onOpenSettings)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
            }
        }
        .padding(12)
        .background(Color(nsColor: .controlBackgroundColor))
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(
                    granted ? Color.green.opacity(0.35) : Color.orange.opacity(0.32),
                    lineWidth: 1
                )
        )
    }
}

// ============================================================================
// Smart Target TextField (Auto-spaces 9-digit device codes every 3 digits)
// ============================================================================

struct SmartTargetTextField: NSViewRepresentable {
    let placeholder: String
    @Binding var text: String
    var fontSize: CGFloat = 14.5
    var onSubmit: (() -> Void)? = nil

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeNSView(context: Context) -> NSTextField {
        let tf = NSTextField()
        tf.placeholderString = placeholder
        tf.bezelStyle = .roundedBezel
        tf.isBordered = true
        tf.isBezeled = true
        tf.drawsBackground = true
        tf.usesSingleLineMode = true
        tf.lineBreakMode = .byTruncatingTail
        tf.cell?.sendsActionOnEndEditing = false
        tf.target = context.coordinator
        tf.action = #selector(Coordinator.handleTextFieldAction(_:))
        tf.font = .monospacedSystemFont(ofSize: fontSize, weight: .regular)
        let initialFormatted = DeviceCodeFormatter.formatInput(text)
        tf.stringValue = initialFormatted
        context.coordinator.lastFormattedText = initialFormatted
        tf.delegate = context.coordinator
        return tf
    }

    func updateNSView(_ nsView: NSTextField, context: Context) {
        context.coordinator.parent = self
        nsView.placeholderString = placeholder
        if let editor = nsView.currentEditor() as? NSTextView, editor.hasMarkedText() {
            return
        }
        let formatted = DeviceCodeFormatter.formatInput(text)
        if nsView.stringValue != formatted {
            nsView.stringValue = formatted
            context.coordinator.lastFormattedText = formatted
        }
    }

    @MainActor
    final class Coordinator: NSObject, NSTextFieldDelegate {
        var parent: SmartTargetTextField
        var lastFormattedText: String = ""
        private var isApplyingFormat = false

        init(parent: SmartTargetTextField) {
            self.parent = parent
        }

        func controlTextDidChange(_ obj: Notification) {
            guard !isApplyingFormat,
                  let field = obj.object as? NSTextField else { return }

            let editor = (obj.userInfo?["NSFieldEditor"] as? NSTextView)
                ?? (field.currentEditor() as? NSTextView)
            if let editor, editor.hasMarkedText() {
                return
            }

            let raw = field.stringValue
            let cursor = editor?.selectedRange().location ?? (raw as NSString).length
            let (formatted, newCursor) = DeviceCodeFormatter.formatInputWithCursor(
                raw,
                cursorUTF16Offset: cursor,
                previousFormatted: lastFormattedText
            )

            lastFormattedText = formatted
            if formatted != raw {
                isApplyingFormat = true
                field.stringValue = formatted
                if let editor {
                    let clamped = min(max(0, newCursor), (formatted as NSString).length)
                    editor.selectedRange = NSRange(location: clamped, length: 0)
                }
                isApplyingFormat = false
            }

            if parent.text != formatted {
                parent.text = formatted
            }
        }

        private var lastSubmitAt: CFAbsoluteTime = 0

        private func triggerSubmitIfNeeded() -> Bool {
            guard let onSubmit = parent.onSubmit else { return false }
            let now = CFAbsoluteTimeGetCurrent()
            if now - lastSubmitAt >= 0.08 {
                lastSubmitAt = now
                onSubmit()
            }
            return true
        }

        @objc func handleTextFieldAction(_ sender: NSTextField) {
            // Fires when AppKit ends single-line editing via Return or Numeric Keypad Enter (`\u{03}`).
            _ = triggerSubmitIfNeeded()
        }

        func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
            if commandSelector == #selector(NSResponder.insertNewline(_:)) ||
               commandSelector == #selector(NSResponder.insertLineBreak(_:)) ||
               commandSelector == #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)) {
                return triggerSubmitIfNeeded()
            }
            return false
        }
    }
}
