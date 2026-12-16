import Combine
import CryptoKit
import Foundation
import SwiftUI
import UIKit

enum MobileTab: Int, CaseIterable, Hashable {
    case connect = 0
    case devices = 1
    case remote = 2
    case settings = 3
}

enum MobileConnectionPhase: Equatable {
    case idle
    case connecting(String)
    case connected(String)
    case error(String)

    var isConnected: Bool {
        if case .connected = self { return true }
        return false
    }

    var isConnecting: Bool {
        if case .connecting = self { return true }
        return false
    }

    var hostName: String {
        if case .connected(let name) = self { return name }
        return ""
    }
}

enum RemoteWindowLayoutMode: String, CaseIterable, Identifiable {
    case preserve = "preserve"
    case snugAdaptive = "snug"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .preserve: return L10n.t("layout.preserve")
        case .snugAdaptive: return L10n.t("layout.adaptive")
        }
    }

    var shortLabel: String {
        switch self {
        case .preserve: return L10n.t("layout.preserve_short")
        case .snugAdaptive: return L10n.t("layout.adaptive_short")
        }
    }

    var systemImage: String {
        switch self {
        case .preserve: return "macwindow"
        case .snugAdaptive: return "arrow.up.left.and.arrow.down.right.square"
        }
    }
}

enum MobileHeightOverflowPolicy: UInt32, CaseIterable, Identifiable {
    case proportionalFit = 0
    case preserveWidth = 1

    var id: UInt32 { rawValue }

    var label: String {
        switch self {
        case .proportionalFit: return L10n.t("snug.height_proportional")
        case .preserveWidth: return L10n.t("snug.height_preserve_width")
        }
    }
}

enum MobileDisconnectGracePreset: Int, CaseIterable, Identifiable {
    case immediate = 0
    case sec15 = 15
    case sec60 = 60

    var id: Int { rawValue }

    var label: String {
        switch self {
        case .immediate: return L10n.t("snug.grace_0")
        case .sec15: return L10n.t("snug.grace_15")
        case .sec60: return L10n.t("snug.grace_60")
        }
    }
}

enum TouchControlMode: String, CaseIterable, Identifiable {
    case snugTouch = "snug"
    case trackpad = "trackpad"
    case directTouch = "direct"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .snugTouch: return L10n.t("mode.snug_touch")
        case .trackpad: return L10n.t("mode.trackpad")
        case .directTouch: return L10n.t("mode.direct_touch")
        }
    }

    var shortLabel: String {
        switch self {
        case .snugTouch: return L10n.t("mode.snug_touch_short")
        case .trackpad: return L10n.t("mode.trackpad")
        case .directTouch: return L10n.t("mode.direct_touch")
        }
    }

    var systemImage: String {
        switch self {
        case .snugTouch: return "hand.draw"
        case .trackpad: return "cursorarrow.motionlines"
        case .directTouch: return "hand.tap"
        }
    }
}

enum MobileDensityPreset: String, CaseIterable, Identifiable {
    case auto = "auto"
    case sharp = "sharp"
    case wide = "wide"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .auto: return L10n.t("ws.density_auto")
        case .sharp: return L10n.t("ws.density_sharp")
        case .wide: return L10n.t("ws.density_wide")
        }
    }
}

enum RemoteAppLibraryTab: String, CaseIterable, Identifiable {
    case running = "running"
    case all = "all"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .running: return L10n.t("ws.tab_running")
        case .all: return L10n.t("ws.tab_all_apps")
        }
    }
}

enum VideoFitMode: String, CaseIterable, Identifiable {
    case fit = "fit"
    case fill = "fill"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .fit: return L10n.t("fit.short")
        case .fill: return L10n.t("fill.short")
        }
    }

    var fullLabel: String {
        switch self {
        case .fit: return L10n.t("fit.full")
        case .fill: return L10n.t("fill.full")
        }
    }

    var systemImage: String {
        switch self {
        case .fit: return "rectangle.arrowtriangle.2.inward"
        case .fill: return "rectangle.arrowtriangle.2.outward"
        }
    }
}

struct RemoteNotificationBanner: Identifiable, Equatable {
    let id = UUID()
    let appBundleID: String
    let title: String
    let subtitle: String
    let body: String
    let receivedAt = Date()
}

private final class LockedValue<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: T

    init(_ initial: T) {
        self.storage = initial
    }

    var value: T {
        get {
            lock.lock()
            defer { lock.unlock() }
            return storage
        }
        set {
            lock.lock()
            storage = newValue
            lock.unlock()
        }
    }
}

private struct E2EConfig {
    let target: String
    let pin: String
    let appBundleID: String
    let autoTest: Bool
    let landscape: Bool
    var openedApp: Bool = false
    var decodedMilestoneLogged: Bool = false
    var autoTestSent: Bool = false
    var landscapeRequested: Bool = false
    var landscapeConfirmedLogged: Bool = false
}

@MainActor
final class MobileSessionViewModel: ObservableObject {
    @Published var selectedTab: MobileTab = .connect
    @Published var phase: MobileConnectionPhase = .idle
    @Published var lastConnectWasAuthRejected: Bool = false
    @Published var statusMessage: String = L10n.t("vm.disconnected")
    @Published var linkBadge: String = ""
    @Published var linkRttMs: UInt32 = 0
    @Published var discoveredPeers: [DiscoveredPeer] = []
    @Published var identity: IdentitySnapshotModel?
    @Published var remoteApps: [RemoteAppSummary] = []
    @Published var appIcons: [String: UIImage] = [:]

    // Multi-window topology & popovers
    @Published var remoteWindows: [WindowTopologyItem] = []
    @Published var normalWindows: [WindowTopologyItem] = []
    @Published var activePopovers: [WindowTopologyItem] = []
    @Published var popoverRenderers: [UInt32: IOSVideoDisplayRenderer] = [:]
    @Published var popoverReadyIDs: Set<UInt32> = []
    @Published var selectedWindowID: UInt32 = 0
    @Published var windowSwitchNotice: String?
    @Published var proactiveTabRevealTick: Int = 0
    @Published var pinLandscapeTabBar: Bool = false

    @Published var showAppLauncher: Bool = true
    @Published var showDebugHUD: Bool = false
    @Published var remoteAudioEnabled: Bool = UserDefaults.standard.object(forKey: "openuu.ios.remoteAudioEnabled") as? Bool ?? true {
        didSet {
            UserDefaults.standard.set(remoteAudioEnabled, forKey: "openuu.ios.remoteAudioEnabled")
            audioPlayer.setMuted(!remoteAudioEnabled)
            if phase.isConnected {
                bridge.sendAudioControl(enabled: remoteAudioEnabled, muteHost: muteHostAudio)
            }
        }
    }
    @Published var muteHostAudio: Bool = UserDefaults.standard.object(forKey: "openuu.ios.muteHostAudio") as? Bool ?? true {
        didSet {
            UserDefaults.standard.set(muteHostAudio, forKey: "openuu.ios.muteHostAudio")
            if phase.isConnected {
                bridge.sendAudioControl(enabled: remoteAudioEnabled, muteHost: muteHostAudio)
            }
        }
    }
    @Published var touchMode: TouchControlMode = TouchControlMode(
        rawValue: UserDefaults.standard.string(forKey: "openuu.ios.defaultTouchMode") ?? TouchControlMode.snugTouch.rawValue
    ) ?? .snugTouch
    @Published var windowLayoutMode: RemoteWindowLayoutMode = RemoteWindowLayoutMode(
        rawValue: UserDefaults.standard.string(forKey: "openuu.ios.windowLayoutMode") ?? RemoteWindowLayoutMode.snugAdaptive.rawValue
    ) ?? .snugAdaptive {
        didSet {
            guard windowLayoutMode != oldValue else { return }
            UserDefaults.standard.set(windowLayoutMode.rawValue, forKey: "openuu.ios.windowLayoutMode")
            if windowLayoutMode == .snugAdaptive && !userOverrodeTouchModeInSession && !isRemoteAndroidHost {
                touchMode = .snugTouch
            }
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var windowDensityPercent: Int = {
        let saved = UserDefaults.standard.integer(forKey: "openuu.ios.windowDensityPct")
        return (75...150).contains(saved) ? saved : 100
    }() {
        didSet {
            UserDefaults.standard.set(windowDensityPercent, forKey: "openuu.ios.windowDensityPct")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var heightOverflowPolicy: MobileHeightOverflowPolicy = MobileHeightOverflowPolicy(
        rawValue: UInt32(UserDefaults.standard.integer(forKey: "openuu.ios.heightOverflowPolicy"))
    ) ?? .proportionalFit {
        didSet {
            UserDefaults.standard.set(Int(heightOverflowPolicy.rawValue), forKey: "openuu.ios.heightOverflowPolicy")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var deferRestoreUntilDisconnect: Bool = UserDefaults.standard.object(forKey: "openuu.ios.deferRestoreUntilDisconnect") as? Bool ?? false {
        didSet {
            UserDefaults.standard.set(deferRestoreUntilDisconnect, forKey: "openuu.ios.deferRestoreUntilDisconnect")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var followOrientationResize: Bool = UserDefaults.standard.object(forKey: "openuu.ios.followOrientationResize") as? Bool ?? true {
        didSet {
            UserDefaults.standard.set(followOrientationResize, forKey: "openuu.ios.followOrientationResize")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var disconnectGracePreset: MobileDisconnectGracePreset = {
        if UserDefaults.standard.object(forKey: "openuu.ios.disconnectGraceSecs") != nil {
            let v = UserDefaults.standard.integer(forKey: "openuu.ios.disconnectGraceSecs")
            return MobileDisconnectGracePreset(rawValue: v) ?? .sec15
        }
        return .sec15
    }() {
        didSet {
            UserDefaults.standard.set(disconnectGracePreset.rawValue, forKey: "openuu.ios.disconnectGraceSecs")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var layoutExcludedBundleIDs: [String] = UserDefaults.standard.stringArray(forKey: "openuu.ios.layoutExcludedApps") ?? [] {
        didSet {
            UserDefaults.standard.set(layoutExcludedBundleIDs, forKey: "openuu.ios.layoutExcludedApps")
            if phase.isConnected {
                syncMobileViewportToHost(force: true)
            }
        }
    }
    @Published var remotePeerOS: String = ""
    @Published var densityPreset: MobileDensityPreset = MobileDensityPreset(
        rawValue: UserDefaults.standard.string(forKey: "openuu.ios.densityPreset") ?? "auto"
    ) ?? .auto {
        didSet {
            UserDefaults.standard.set(densityPreset.rawValue, forKey: "openuu.ios.densityPreset")
            switch densityPreset {
            case .auto: windowDensityPercent = 100
            case .sharp: windowDensityPercent = 125
            case .wide: windowDensityPercent = 85
            }
        }
    }
    @Published var appLibraryTab: RemoteAppLibraryTab = .running {
        didSet {
            if appLibraryTab == .all && phase.isConnected {
                requestAllInstalledAppsIfNeeded()
            }
        }
    }
    @Published var hasLoadedInstalledApps: Bool = false
    @Published var pinnedAppBundleIDs: [String] = UserDefaults.standard.stringArray(forKey: "openuu.ios.pinnedApps") ?? [] {
        didSet {
            UserDefaults.standard.set(pinnedAppBundleIDs, forKey: "openuu.ios.pinnedApps")
        }
    }
    @Published var currentFontZoomOffset: Int32 = 0
    @Published var manualFullscreen: Bool = false
    @Published var videoFitMode: VideoFitMode = .fit
    @Published var streamQualityPreset: StreamQualityPreset = StreamQualityPreset(
        rawValue: UserDefaults.standard.string(forKey: "openuu.ios.streamQuality") ?? "auto"
    ) ?? .auto {
        didSet {
            UserDefaults.standard.set(streamQualityPreset.rawValue, forKey: "openuu.ios.streamQuality")
            if phase.isConnected {
                syncStreamQualityToHost(force: true)
            }
        }
    }
    @Published var isLandscape: Bool = false
    @Published var showGestureGuide: Bool = false
    @Published var gestureFeedbackBadge: String?
    @Published var cursorPos: CGPoint = CGPoint(x: 0.5, y: 0.5)
    @Published var cursorKind: String = "arrow"
    @Published var stickyModifiers: UInt32 = 0
    @Published var videoTelemetry: VideoStreamTelemetry = .empty
    @Published var notificationBanner: RemoteNotificationBanner?
    @Published var logs: [String] = []
    @Published private(set) var tailscaleMode = 0

    func setTailscaleMode(_ mode: Int) {
        bridge.setTailscaleMode(mode)
        tailscaleMode = mode
        UserDefaults.standard.set(mode, forKey: "openuu.ios.tailscaleMode")
    }

    @Published var wanConfig: WanConfigModel = .default

    // Connect form & canvas zoom state
    @Published var targetInput: String = ""
    @Published var connectingStartedAt: Date?
    @Published var portInput: String = "\(OpenUUConstants.defaultPort)"
    @Published var pinInput: String = ""
    @Published var canvasZoomScale: CGFloat = 1.0
    @Published var canvasResetToken: Int = 0
    @Published var canvasZoomCommandScale: CGFloat = 1.0
    @Published var canvasZoomCommandToken: Int = 0

    let bridge: OpenUUBridge
    let deviceBook: DeviceBookStore
    #if !OPENUU_APP_STORE
    var updater = MobileAppUpdater()
    #endif
    let videoRenderer = IOSVideoDisplayRenderer()
    let audioPlayer = IOSAudioStreamPlayer()
    private var observationCancellables: Set<AnyCancellable> = []

    private let activeWindowIDBox = LockedValue<UInt32>(0)
    private let popoverRenderersBox = LockedValue<[UInt32: IOSVideoDisplayRenderer]>([:])
    private let knownPopoverIDsBox = LockedValue<Set<UInt32>>([])
    private let pendingWindowPacketsBox = LockedValue<[UInt32: [EncodedVideoPacket]]>([:])
    private let userPausedAtLauncherBox = LockedValue<Bool>(false)

    // Window auto-focus & history tracking
    private var knownNormalWindowIDs: Set<UInt32> = []
    private var hadPriorTopology: Bool = false
    private var windowHistory: [UInt32] = []
    private var windowNoticeTask: Task<Void, Never>?

    // Popover drag target lock (from MOUSE_DOWN until MOUSE_UP)
    private var dragTargetWindowID: UInt32 = 0
    private var dragTargetRelX: Float = 0
    private var dragTargetRelY: Float = 0

    private let cachesDir: URL
    private let e2eLogURL: URL
    private var e2eConfig: E2EConfig?
    private var lastConnectedTarget: String = ""
    private var lastConnectedPort: UInt16 = OpenUUConstants.defaultPort
    private var lastConnectedPin: String = ""
    private var autoOpenDesktopOnConnect: Bool = false
    private var currentLinkMode: String = ""
    private var currentLinkTransport: String?
    private var lastSentStreamQuality: ResolvedStreamQuality?
    private var lastSyncedClipHash: String = ""
    private var userOverrodeTouchModeInSession: Bool = false
    private var stablePortraitCanvasSize: CGSize = .zero
    private var stableLandscapeCanvasSize: CGSize = .zero
    private var activeCanvasIsLandscape: Bool = false
    private var lastSentViewportKey: String = ""
    private var pendingFullDesktopSelect: Bool = false
    private var discoveryTask: Task<Void, Never>?
    private var bannerDismissTask: Task<Void, Never>?
    private nonisolated(unsafe) var pasteboardObservers: [NSObjectProtocol] = []

    private static let maxLogs = 250

    init() {
        let appSupportRoot = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support")
        let openuuSupport = appSupportRoot.appendingPathComponent("OpenUU", isDirectory: true)
        let cachesRoot = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory())

        self.cachesDir = cachesRoot
        self.e2eLogURL = cachesRoot.appendingPathComponent("openuu_e2e.log")

        let deviceName = UIDevice.current.name.trimmingCharacters(in: .whitespacesAndNewlines)
        let finalDeviceName = deviceName.isEmpty ? "OpenUU-iOS" : deviceName

        self.bridge = OpenUUBridge(
            deviceName: finalDeviceName,
            appSupportDir: openuuSupport,
            cachesDir: cachesRoot
        )
        self.deviceBook = DeviceBookStore(appSupportDir: openuuSupport)

        let savedMode = UserDefaults.standard.integer(forKey: "openuu.ios.tailscaleMode")
        setTailscaleMode((0...2).contains(savedMode) ? savedMode : 0)
        setupBridgeCallbacks()
        setupRendererCallbacks()
        setupPasteboardObservers()

        bridge.startDiscovery()
        refreshIdentityAndDeviceBook()
        startDiscoveryPolling()
        appendLog(L10n.f("vm.core_ready", finalDeviceName, MobileAppVersion.display))

        #if !OPENUU_APP_STORE
        updater.coordURLProvider = { [weak self] in
            self?.wanConfig.coord_url ?? OpenUUConstants.defaultCoordURL
        }
        updater.onLog = { [weak self] msg in
            self?.appendLog(L10n.f("vm.upd_prefix", msg))
        }
        updater.objectWillChange.sink { [weak self] _ in
            self?.objectWillChange.send()
        }.store(in: &observationCancellables)
        #endif
        AppLanguageManager.shared.objectWillChange.sink { [weak self] _ in
            self?.objectWillChange.send()
        }.store(in: &observationCancellables)
        NotificationCenter.default.addObserver(
            forName: .openuuLanguageDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshLocalizedLinkBadge()
            }
        }
        #if !OPENUU_APP_STORE
        updater.startScheduledChecks()
        #endif

        checkAndStartE2EIfConfigured()
    }

    deinit {
        discoveryTask?.cancel()
        bannerDismissTask?.cancel()
        windowNoticeTask?.cancel()
        for obs in pasteboardObservers {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    // MARK: - Setup Callbacks

    private func setupBridgeCallbacks() {
        bridge.onStatus = { [weak self] msg in
            Task { @MainActor [weak self] in
                self?.handleStatusMessage(msg)
            }
        }

        bridge.onControlEvent = { [weak self] evt in
            Task { @MainActor [weak self] in
                self?.handleControlEvent(evt)
            }
        }

        bridge.onProbeResults = { [weak self] results in
            Task { @MainActor [weak self] in
                self?.deviceBook.applyProbeResults(results)
            }
        }

        let renderer = videoRenderer
        let windowBox = activeWindowIDBox
        let popRenderersBox = popoverRenderersBox
        let popIDsBox = knownPopoverIDsBox
        let pendingBox = pendingWindowPacketsBox
        let pausedBox = userPausedAtLauncherBox
        bridge.onVideoFrame = { [weak self] packet in
            var active = windowBox.value
            let popMap = popRenderersBox.value
            let isKnownPopover = (popMap[packet.windowID] != nil) || popIDsBox.value.contains(packet.windowID)

            if active == 0 && packet.windowID != 0 && !isKnownPopover && !pausedBox.value {
                active = packet.windowID
                windowBox.value = active
                let adoptedID = packet.windowID
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if self.selectedWindowID == 0 && !self.userPausedAtLauncherBox.value {
                        self.selectedWindowID = adoptedID
                        self.showAppLauncher = false
                        self.recomputeWindowBuckets(allWindows: self.remoteWindows, selectedID: adoptedID)
                        self.syncMobileViewportToHost(force: true)
                    }
                }
            }

            if packet.windowID == active {
                renderer.enqueue(packet: packet)
            } else if let popRenderer = popMap[packet.windowID] {
                popRenderer.enqueue(packet: packet)
            } else if isKnownPopover {
                Task { @MainActor [weak self] in
                    self?.popoverRenderer(for: packet.windowID).enqueue(packet: packet)
                }
            } else if packet.windowID != 0 {
                // Buffer early frames arriving over QUIC before WindowTopology is processed on MainActor!
                var pending = pendingBox.value
                let isKey = (packet.flags & 0x01) != 0
                if pending[packet.windowID] == nil && pending.count >= 12, let firstKey = pending.keys.first {
                    pending.removeValue(forKey: firstKey)
                }
                var list = pending[packet.windowID] ?? []
                if isKey {
                    list.removeAll(keepingCapacity: true)
                    list.append(packet)
                } else if list.count < 10 {
                    list.append(packet)
                }
                pending[packet.windowID] = list
                pendingBox.value = pending
            }
        }

        let player = audioPlayer
        bridge.onAudioFrame = { packet in
            player.enqueue(packet)
        }
    }

    private func setupRendererCallbacks() {
        videoRenderer.onTelemetryUpdated = { [weak self] telemetry in
            Task { @MainActor [weak self] in
                guard let self else { return }
                guard telemetry.windowID == 0 || telemetry.windowID == self.activeWindowIDBox.value else { return }
                self.videoTelemetry = telemetry
                self.handleDecodedFramesProgress(telemetry)
            }
        }
        videoRenderer.onRequestKeyframe = { [weak self] in
            Task { @MainActor [weak self] in
                self?.requestKeyframeNow()
            }
        }
    }

    private func setupPasteboardObservers() {
        let center = NotificationCenter.default
        let o1 = center.addObserver(forName: UIPasteboard.changedNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.phase.isConnected else { return }
                self.pushLocalClipboardToHost(silent: true)
            }
        }
        let o2 = center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.phase.isConnected else { return }
                self.pushLocalClipboardToHost(silent: true)
            }
        }
        pasteboardObservers = [o1, o2]
    }

    private func startDiscoveryPolling() {
        discoveryTask?.cancel()
        let bridgeRef = bridge
        discoveryTask = Task { [weak self] in
            while !Task.isCancelled {
                let peers = await Task.detached(priority: .utility) {
                    bridgeRef.listPeers()
                }.value
                await MainActor.run {
                    self?.discoveredPeers = peers
                }
                try? await Task.sleep(for: .seconds(2.5))
            }
        }
    }

    // MARK: - Connection & Identity

    func refreshIdentityAndDeviceBook() {
        if let snap = bridge.getIdentitySnapshot() {
            identity = snap
            wanConfig = snap.wan_config
            deviceBook.syncFromTrustedPeers(snap.trusted_peers)
        }
    }

    func connectFromForm() {
        let cleanTarget = DeviceCodeFormatter.sanitizeForUse(targetInput)
        guard !cleanTarget.isEmpty else { return }
        let port = UInt16(portInput.trimmingCharacters(in: .whitespacesAndNewlines)) ?? OpenUUConstants.defaultPort
        connectSmart(target: cleanTarget, port: port, pin: pinInput.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    func connectSmart(target: String, port: UInt16 = OpenUUConstants.defaultPort, pin: String = "", autoOpenDesktop: Bool = false) {
        let cleanTarget = DeviceCodeFormatter.sanitizeForUse(target)
        guard !cleanTarget.isEmpty else { return }
        clearWindowTrackingState()
        lastConnectWasAuthRejected = false
        lastConnectedTarget = cleanTarget
        lastConnectedPort = port
        lastConnectedPin = pin
        autoOpenDesktopOnConnect = autoOpenDesktop
        connectingStartedAt = Date()
        let pretty = DeviceCodeFormatter.formatInput(cleanTarget)
        phase = .connecting(L10n.f("vm.connecting_to", pretty))
        statusMessage = L10n.f("vm.connecting_to", pretty)
        linkBadge = L10n.t("vm.handshaking")
        appendLog(L10n.f("vm.log_smart_connect", cleanTarget))
        let ok = bridge.connectSmart(target: cleanTarget, defaultPort: port, pin: pin)
        if !ok {
            connectingStartedAt = nil
            phase = .error(L10n.t("vm.err_invalid_params"))
            appendLog(L10n.t("vm.log_smart_invalid"))
        }
    }

    func connectDirect(hostIP: String, port: UInt16, pin: String) {
        if tailscaleMode != 0 {
            connectSmart(target: hostIP, port: port, pin: pin)
            return
        }
        let cleanIP = hostIP.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanIP.isEmpty else { return }
        clearWindowTrackingState()
        lastConnectWasAuthRejected = false
        lastConnectedTarget = cleanIP
        lastConnectedPort = port
        lastConnectedPin = pin
        autoOpenDesktopOnConnect = false
        connectingStartedAt = Date()
        phase = .connecting(L10n.f("vm.connecting_direct", cleanIP, port))
        statusMessage = L10n.f("vm.connecting_direct", cleanIP, port)
        linkBadge = L10n.t("vm.direct_handshaking")
        appendLog(L10n.f("vm.log_lan_connect", cleanIP, port))
        let ok = bridge.connectClient(hostIP: cleanIP, port: port, pin: pin)
        if !ok {
            connectingStartedAt = nil
            phase = .error(L10n.t("vm.err_invalid_direct"))
        }
    }

    func elapsedConnectingSeconds(at now: Date = Date()) -> Int {
        guard let start = connectingStartedAt else { return 0 }
        return max(0, Int(now.timeIntervalSince(start)))
    }

    func clearConnectionError() {
        if case .error = phase {
            phase = .idle
        }
    }

    func disconnect() {
        bridge.disconnect()
        resetSessionState()
        connectingStartedAt = nil
        phase = .idle
        statusMessage = L10n.t("vm.disconnected_done")
        appendLog(L10n.t("vm.log_user_disconnect"))
    }

    private func clearWindowTrackingState() {
        knownNormalWindowIDs.removeAll()
        hadPriorTopology = false
        userPausedAtLauncherBox.value = false
        pendingFullDesktopSelect = false
        windowHistory.removeAll()
        windowNoticeTask?.cancel()
        windowNoticeTask = nil
        windowSwitchNotice = nil
        popoverReadyIDs.removeAll()
        pendingWindowPacketsBox.value = [:]
        dragTargetWindowID = 0
        dragTargetRelX = 0
        dragTargetRelY = 0
    }

    private func drainPendingPackets(for windowID: UInt32, into renderer: IOSVideoDisplayRenderer) {
        var map = pendingWindowPacketsBox.value
        guard let buffered = map.removeValue(forKey: windowID), !buffered.isEmpty else { return }
        pendingWindowPacketsBox.value = map
        for pkt in buffered {
            renderer.enqueue(packet: pkt)
        }
    }

    private func releaseAllPopoverRenderers() {
        for (_, r) in popoverRenderers {
            r.flushAndRemoveImage()
        }
        popoverRenderers.removeAll()
        popoverReadyIDs.removeAll()
        popoverRenderersBox.value = [:]
        knownPopoverIDsBox.value = []
    }

    @discardableResult
    func popoverRenderer(for windowID: UInt32) -> IOSVideoDisplayRenderer {
        if let existing = popoverRenderers[windowID] {
            return existing
        }
        let renderer = IOSVideoDisplayRenderer()
        let bridgeRef = bridge
        renderer.onRequestKeyframe = {
            bridgeRef.requestKeyframe(windowID: windowID)
        }
        renderer.onFirstFrameDecoded = { [weak self] in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if self.activePopovers.contains(where: { $0.window_id == windowID }) {
                    self.popoverReadyIDs.insert(windowID)
                }
            }
        }
        popoverRenderers[windowID] = renderer
        popoverRenderersBox.value = popoverRenderers
        drainPendingPackets(for: windowID, into: renderer)
        return renderer
    }

    private func recomputeWindowBuckets(allWindows: [WindowTopologyItem], selectedID: UInt32) {
        let normals = allWindows.filter { $0.kind != 2 }
        normalWindows = normals

        let popovers = allWindows.filter { pop in
            pop.kind == 2 && (
                pop.parent_window_id == selectedID
                    || pop.parent_window_id == 0
                    || normals.count <= 1
            )
        }
        activePopovers = popovers

        let activePopoverIDs = Set(popovers.map(\.window_id))
        var changedMap = false
        for pop in popovers {
            let r: IOSVideoDisplayRenderer
            if let existing = popoverRenderers[pop.window_id] {
                r = existing
            } else {
                r = popoverRenderer(for: pop.window_id)
                changedMap = true
            }
            drainPendingPackets(for: pop.window_id, into: r)
        }
        for existingID in Array(popoverRenderers.keys) where !activePopoverIDs.contains(existingID) {
            if let removed = popoverRenderers.removeValue(forKey: existingID) {
                removed.flushAndRemoveImage()
                changedMap = true
            }
        }
        if changedMap {
            popoverRenderersBox.value = popoverRenderers
        }
        let trimmedReady = popoverReadyIDs.intersection(activePopoverIDs)
        if trimmedReady != popoverReadyIDs {
            popoverReadyIDs = trimmedReady
        }
        knownPopoverIDsBox.value = Set(allWindows.filter { $0.kind == 2 }.map(\.window_id))
    }

    private func resetSessionState() {
        audioPlayer.stop()
        activeWindowIDBox.value = 0
        clearWindowTrackingState()
        releaseAllPopoverRenderers()
        selectedWindowID = 0
        remoteApps = []
        remoteWindows = []
        normalWindows = []
        activePopovers = []
        showAppLauncher = true
        manualFullscreen = false
        gestureFeedbackBadge = nil
        linkBadge = ""
        linkRttMs = 0
        currentLinkMode = ""
        currentLinkTransport = nil
        remotePeerOS = ""
        userOverrodeTouchModeInSession = false
        hasLoadedInstalledApps = false
        appLibraryTab = .running
        currentFontZoomOffset = 0
        lastSentViewportKey = ""
        lastSentStreamQuality = nil
        stickyModifiers = 0
        videoTelemetry = .empty
        canvasZoomScale = 1.0
        canvasZoomCommandScale = 1.0
        canvasResetToken += 1
        videoRenderer.setWanJitterMode(false)
        videoRenderer.resetStream(resetDecodedCounter: true)
    }

    // MARK: - Remote Apps & Windows

    func refreshRemoteApps(includeInstalled: Bool? = nil) {
        let wantInstalled = includeInstalled ?? (appLibraryTab == .all || hasLoadedInstalledApps)
        if wantInstalled {
            hasLoadedInstalledApps = true
        }
        bridge.requestAppList(includeInstalled: wantInstalled)
    }

    func requestAllInstalledAppsIfNeeded() {
        if !hasLoadedInstalledApps {
            hasLoadedInstalledApps = true
            bridge.requestAppList(includeInstalled: true)
        }
    }

    func isAppPinned(_ bundleID: String) -> Bool {
        pinnedAppBundleIDs.contains(bundleID)
    }

    func togglePinApp(_ bundleID: String) {
        guard !bundleID.isEmpty else { return }
        if let idx = pinnedAppBundleIDs.firstIndex(of: bundleID) {
            pinnedAppBundleIDs.remove(at: idx)
        } else {
            pinnedAppBundleIDs.insert(bundleID, at: 0)
        }
    }

    var isRemoteAndroidHost: Bool {
        remotePeerOS == "android"
    }

    func setUserTouchMode(_ mode: TouchControlMode, persistDefault: Bool = false) {
        userOverrodeTouchModeInSession = true
        if persistDefault || !isRemoteAndroidHost {
            UserDefaults.standard.set(mode.rawValue, forKey: "openuu.ios.defaultTouchMode")
        }
        touchMode = mode
    }

    func cycleUserTouchMode() {
        let next: TouchControlMode
        switch touchMode {
        case .snugTouch: next = .trackpad
        case .trackpad: next = .directTouch
        case .directTouch: next = isRemoteAndroidHost ? .trackpad : .snugTouch
        }
        setUserTouchMode(next)
    }

    var isFullDesktopActive: Bool {
        selectedWindowID == OpenUUConstants.fullDesktopWindowID
    }

    var activeWindowBundleID: String {
        guard selectedWindowID != 0 else { return "" }
        if isFullDesktopActive { return OpenUUConstants.fullDesktopBundleID }
        if let app = remoteApps.first(where: { $0.windows.contains(where: { $0.window_id == selectedWindowID }) }) {
            return app.bundle_id
        }
        return ""
    }

    var activeWindowAppName: String {
        let bid = activeWindowBundleID
        guard !bid.isEmpty else { return "" }
        return remoteApps.first(where: { $0.bundle_id == bid })?.name ?? ""
    }

    var activeWindowDisplayTitle: String {
        guard selectedWindowID != 0 else { return L10n.t("ws.apps") }
        if isFullDesktopActive { return L10n.t("ws.full_desktop_title") }
        if let win = normalWindows.first(where: { $0.window_id == selectedWindowID }) {
            return win.displayTitle
        }
        return activeWindowAppName.isEmpty ? L10n.t("ws.current_window") : activeWindowAppName
    }

    var activeWindowAppIcon: UIImage? {
        let bid = activeWindowBundleID
        guard !bid.isEmpty else { return nil }
        return appIcons[bid]
    }

    var canUseWindowLayoutFitting: Bool {
        !isRemoteAndroidHost && selectedWindowID != 0 && !isFullDesktopActive
    }

    var isCurrentAppExcludedFromAdaptive: Bool {
        let bid = activeWindowBundleID
        return !bid.isEmpty && layoutExcludedBundleIDs.contains(bid)
    }

    var effectiveWindowLayoutIsAdaptive: Bool {
        !isRemoteAndroidHost && !isFullDesktopActive && windowLayoutMode == .snugAdaptive && !isCurrentAppExcludedFromAdaptive
    }

    var estimatedRemoteLogicalWidthPt: Int {
        let canvas = effectiveStableCanvasSize()
        let isPad = UIDevice.current.userInterfaceIdiom == .pad
        let isLandscapeCanvas = canvas.width > canvas.height
        let base: Double
        if isPad {
            base = max(640.0, Double(canvas.width) / 1.24)
        } else if isLandscapeCanvas {
            let ratio = max(0.36, Double(canvas.height / max(canvas.width, 1)))
            base = max(760.0, 430.0 / ratio)
        } else {
            base = 430.0
        }
        let pct = Double(min(max(windowDensityPercent, 75), 150))
        return max(300, Int((base * 100.0 / pct).rounded()))
    }

    func toggleWindowLayoutMode() {
        guard !isRemoteAndroidHost, !isFullDesktopActive else { return }
        if windowLayoutMode == .snugAdaptive && isCurrentAppExcludedFromAdaptive {
            // Re-include current app when user explicitly taps Adaptive in session
            removeExcludedApp(activeWindowBundleID)
            return
        }
        windowLayoutMode = (windowLayoutMode == .snugAdaptive) ? .preserve : .snugAdaptive
    }

    func toggleExcludeCurrentAppFromAdaptive() {
        let bid = activeWindowBundleID
        guard !bid.isEmpty, bid != OpenUUConstants.fullDesktopBundleID else { return }
        if let idx = layoutExcludedBundleIDs.firstIndex(of: bid) {
            layoutExcludedBundleIDs.remove(at: idx)
        } else {
            layoutExcludedBundleIDs.append(bid)
        }
    }

    func removeExcludedApp(_ bundleID: String) {
        layoutExcludedBundleIDs.removeAll { $0 == bundleID }
    }

    func setWindowDensityPercent(_ pct: Int) {
        let snapped = min(max(((pct + 2) / 5) * 5, 75), 150)
        if windowDensityPercent != snapped {
            windowDensityPercent = snapped
        }
    }

    func adjustWindowDensity(delta: Int) {
        setWindowDensityPercent(windowDensityPercent + delta)
    }

    func forceRestoreAllHostWindows() {
        guard phase.isConnected, !isRemoteAndroidHost else { return }
        let curWin = selectedWindowID
        lastSentViewportKey = "disabled:w=\(curWin)"
        bridge.sendMobileViewport(
            enabled: false,
            canvasWidthPt: 0,
            canvasHeightPt: 0,
            devicePixelRatio: Float(UIScreen.main.scale),
            targetWindowID: curWin,
            forceRestoreAll: true
        )
        showWindowSwitchNotice(L10n.t("layout.restored_toast"))
    }

    func triggerRightClickAtFocus() {
        guard selectedWindowID != 0 else { return }
        let nx = min(max(cursorPos.x, 0.02), 0.98)
        let ny = min(max(cursorPos.y, 0.02), 0.98)
        sendMouseNormalized(nx: nx, ny: ny, type: 1, button: 1, clickCount: 1)
        sendMouseNormalized(nx: nx, ny: ny, type: 2, button: 1, clickCount: 1)
    }

    func cycleActiveWindow(step: Int) {
        guard normalWindows.count >= 2, step != 0 else { return }
        let curIdx = normalWindows.firstIndex(where: { $0.window_id == selectedWindowID }) ?? 0
        let nextIdx = (curIdx + step + normalWindows.count) % normalWindows.count
        let target = normalWindows[nextIdx]
        selectRemoteWindow(target.window_id)
        showWindowSwitchNotice(target.displayTitle)
    }

    func openRemoteApp(bundleID: String, appName: String, windowID: UInt32 = 0) {
        appendLog(L10n.f("vm.log_open_app", appName, bundleID))
        userPausedAtLauncherBox.value = false
        showAppLauncher = false
        if let app = remoteApps.first(where: { $0.bundle_id == bundleID }) {
            currentFontZoomOffset = app.zoom_steps
        }
        let isFullDesktopReq = (bundleID == OpenUUConstants.fullDesktopBundleID)
        pendingFullDesktopSelect = isFullDesktopReq
        if activeWindowIDBox.value == 0 {
            selectedWindowID = 0
            videoRenderer.resetStream(resetDecodedCounter: true)
        }
        syncStreamQualityToHost(force: true)
        if isFullDesktopReq {
            if normalWindows.contains(where: { $0.window_id == OpenUUConstants.fullDesktopWindowID }) {
                selectRemoteWindow(OpenUUConstants.fullDesktopWindowID)
            } else {
                bridge.sendMobileViewport(
                    enabled: false,
                    canvasWidthPt: 0,
                    canvasHeightPt: 0,
                    devicePixelRatio: Float(UIScreen.main.scale),
                    targetWindowID: OpenUUConstants.fullDesktopWindowID
                )
                lastSentViewportKey = "disabled:w=\(OpenUUConstants.fullDesktopWindowID)"
            }
        } else {
            syncMobileViewportToHost(force: true, targetWindowOverride: windowID)
        }
        bridge.startRemoteSession(bundleID: bundleID, windowID: windowID)
    }

    func performRemoteAppAction(action: Int32, bundleID: String, pid: UInt32 = 0, windowID: UInt32 = 0) {
        guard phase.isConnected else { return }
        bridge.sendAppAction(action: action, bundleID: bundleID, pid: pid, windowID: windowID)
        if action == RemoteAppActionCode.closeWindow && windowID != 0 && remoteWindows.contains(where: { $0.window_id == windowID }) {
            stopRemoteWindow(windowID)
        }
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(320))
            guard let self, self.phase.isConnected else { return }
            self.refreshRemoteApps()
        }
    }

    func syncStreamQualityToHost(force: Bool = false) {
        guard phase.isConnected else { return }
        let resolved = streamQualityPreset.resolveForLink(linkMode: currentLinkMode, rttMs: linkRttMs)
        if !force && resolved == lastSentStreamQuality { return }
        lastSentStreamQuality = resolved
        bridge.sendStreamQuality(resolved)
        appendLog(
            L10n.f(
                "vm.log_quality_synced",
                streamQualityPreset.shortLabel,
                resolved.maxLongEdge,
                resolved.maxFPS,
                resolved.maxBitrateKbps
            )
        )
    }

    func openFullDesktop() {
        openRemoteApp(bundleID: OpenUUConstants.fullDesktopBundleID, appName: L10n.t("ws.full_desktop_title"))
    }

    func selectWindow(_ windowID: UInt32) {
        selectRemoteWindow(windowID)
    }

    func selectRemoteWindow(_ windowID: UInt32) {
        userPausedAtLauncherBox.value = false
        if windowID != 0 {
            pendingFullDesktopSelect = false
        }
        let prev = activeWindowIDBox.value
        if windowID == prev && !showAppLauncher {
            recomputeWindowBuckets(allWindows: remoteWindows, selectedID: windowID)
            return
        }
        if prev != 0 && prev != windowID && remoteWindows.contains(where: { $0.window_id == prev && $0.kind != 2 }) {
            windowHistory.removeAll { $0 == prev }
            windowHistory.append(prev)
        }
        dragTargetWindowID = 0
        dragTargetRelX = 0
        dragTargetRelY = 0
        activeWindowIDBox.value = windowID
        selectedWindowID = windowID
        showAppLauncher = false
        videoRenderer.resetStream(resetDecodedCounter: false)
        if windowID != 0 {
            drainPendingPackets(for: windowID, into: videoRenderer)
        }
        recomputeWindowBuckets(allWindows: remoteWindows, selectedID: windowID)
        syncFontZoomStateForWindow(windowID)
        syncMobileViewportToHost(force: true, targetWindowOverride: windowID)
        if windowID != 0 {
            bridge.requestKeyframe(windowID: windowID)
        }
    }

    func enterRemoteWorkspace() {
        selectedTab = .remote
        if selectedWindowID == 0 && !normalWindows.isEmpty {
            userPausedAtLauncherBox.value = false
            let chosen = windowHistory.last(where: { id in normalWindows.contains(where: { $0.window_id == id }) })
                .flatMap { id in normalWindows.first(where: { $0.window_id == id }) }
                ?? normalWindows.first(where: { $0.kind == 0 })
                ?? normalWindows[0]
            selectRemoteWindow(chosen.window_id)
        }
    }

    var canNavigateBackWindow: Bool {
        let cur = selectedWindowID
        return windowHistory.contains { id in
            id != 0 && id != cur && normalWindows.contains(where: { $0.window_id == id })
        }
    }

    @discardableResult
    func navigateBackWindow() -> Bool {
        let cur = selectedWindowID
        while let prevID = windowHistory.popLast() {
            if let match = normalWindows.first(where: { $0.window_id == prevID && $0.window_id != cur }) {
                userPausedAtLauncherBox.value = false
                dragTargetWindowID = 0
                dragTargetRelX = 0
                dragTargetRelY = 0
                activeWindowIDBox.value = match.window_id
                selectedWindowID = match.window_id
                showAppLauncher = false
                videoRenderer.resetStream(resetDecodedCounter: false)
                drainPendingPackets(for: match.window_id, into: videoRenderer)
                recomputeWindowBuckets(allWindows: remoteWindows, selectedID: match.window_id)
                syncFontZoomStateForWindow(match.window_id)
                syncMobileViewportToHost(force: true, targetWindowOverride: match.window_id)
                bridge.requestKeyframe(windowID: match.window_id)
                showWindowSwitchNotice(L10n.f("vm.notice_back_window", match.displayTitle))
                return true
            }
        }
        return false
    }

    func enterAppLauncherPage() {
        let prev = activeWindowIDBox.value
        if prev != 0 && normalWindows.contains(where: { $0.window_id == prev }) {
            windowHistory.removeAll { $0 == prev }
            windowHistory.append(prev)
        }
        userPausedAtLauncherBox.value = true
        dragTargetWindowID = 0
        dragTargetRelX = 0
        dragTargetRelY = 0
        activeWindowIDBox.value = 0
        selectedWindowID = 0
        showAppLauncher = true
        manualFullscreen = false
        gestureFeedbackBadge = nil
        videoRenderer.resetStream(resetDecodedCounter: true)
        recomputeWindowBuckets(allWindows: remoteWindows, selectedID: 0)
        refreshRemoteApps()
    }

    @discardableResult
    func dismissActivePopoversViaEsc() -> Bool {
        guard let topPop = activePopovers.last else { return false }
        let targetID = activeWindowIDBox.value != 0 ? activeWindowIDBox.value : topPop.window_id
        bridge.sendKey(windowID: targetID, keyCode: MacKeyCodes.escape, isDown: true, isRepeat: false, modifiers: 0)
        bridge.sendKey(windowID: targetID, keyCode: MacKeyCodes.escape, isDown: false, isRepeat: false, modifiers: 0)
        return true
    }

    /// Sends ⌘W to a remote window and stops its stream, switching back to the previous window (never disconnects).
    func closeRemoteWindowTab(_ windowID: UInt32) {
        guard windowID != 0 else { return }
        bridge.sendKey(windowID: windowID, keyCode: MacKeyCodes.w, isDown: true, isRepeat: false, modifiers: MacModifiers.command | 256)
        bridge.sendKey(windowID: windowID, keyCode: MacKeyCodes.w, isDown: false, isRepeat: false, modifiers: MacModifiers.command | 256)
        stopRemoteWindow(windowID)
    }

    func stopRemoteWindow(_ windowID: UInt32) {
        bridge.stopRemoteSession(windowID: windowID)
        knownNormalWindowIDs.remove(windowID)
        windowHistory.removeAll { $0 == windowID }
        let remaining = remoteWindows.filter {
            $0.window_id != windowID && !($0.kind == 2 && $0.parent_window_id == windowID)
        }
        remoteWindows = remaining
        let remainingNormals = remaining.filter { $0.kind != 2 }

        if activeWindowIDBox.value == windowID {
            dragTargetWindowID = 0
            dragTargetRelX = 0
            dragTargetRelY = 0
            var next: UInt32 = 0
            while let candidate = windowHistory.popLast() {
                if remainingNormals.contains(where: { $0.window_id == candidate }) {
                    next = candidate
                    break
                }
            }
            if next == 0 {
                next = (remainingNormals.first(where: { $0.kind == 0 }) ?? remainingNormals.first)?.window_id ?? 0
            }
            activeWindowIDBox.value = next
            selectedWindowID = next
            if next == 0 {
                showAppLauncher = true
                manualFullscreen = false
                gestureFeedbackBadge = nil
                videoRenderer.resetStream(resetDecodedCounter: true)
            } else {
                showAppLauncher = false
                videoRenderer.resetStream(resetDecodedCounter: false)
                bridge.requestKeyframe(windowID: next)
            }
        }
        recomputeWindowBuckets(allWindows: remaining, selectedID: selectedWindowID)
    }

    func requestKeyframeNow() {
        let winID = activeWindowIDBox.value
        guard winID != 0 else { return }
        bridge.requestKeyframe(windowID: winID)
    }

    func resizeActiveWindow(width: Float, height: Float) {
        let winID = activeWindowIDBox.value
        guard winID != 0, width > 0, height > 0 else { return }
        bridge.sendResizeWindow(windowID: winID, width: width, height: height)
        appendLog(L10n.f("vm.log_resize", Int(width), Int(height)))
    }

    // MARK: - Input Dispatch (with Popover Hit-Testing & Drag Lock)

    func currentLogicalSize() -> CGSize {
        let winID = activeWindowIDBox.value
        // Prefer frame-locked logical dimensions (`reportedWidth / 2`) from the currently decoded VideoFrame
        // header so asynchronous topology updates or in-place mobile window fitting never desync pointer coordinates.
        if winID != 0 && (videoTelemetry.windowID == winID || videoTelemetry.windowID == 0),
           videoTelemetry.decodedFrames > 0 {
            let nomW = videoTelemetry.nominalWidth > 0 ? videoTelemetry.nominalWidth : videoTelemetry.encodedWidth
            let nomH = videoTelemetry.nominalHeight > 0 ? videoTelemetry.nominalHeight : videoTelemetry.encodedHeight
            if nomW > 0 && nomH > 0 {
                return CGSize(
                    width: CGFloat(nomW) / 2.0,
                    height: CGFloat(nomH) / 2.0
                )
            }
        }
        if let topo = remoteWindows.first(where: { $0.window_id == winID }),
           topo.width > 0, topo.height > 0 {
            return CGSize(width: CGFloat(topo.width), height: CGFloat(topo.height))
        }
        let nomW = videoTelemetry.nominalWidth > 0 ? videoTelemetry.nominalWidth : videoTelemetry.encodedWidth
        let nomH = videoTelemetry.nominalHeight > 0 ? videoTelemetry.nominalHeight : videoTelemetry.encodedHeight
        if nomW > 0 && nomH > 0 {
            return CGSize(
                width: CGFloat(nomW) / 2.0,
                height: CGFloat(nomH) / 2.0
            )
        }
        return CGSize(width: 960, height: 600)
    }

    func sendPopoverMouseDirect(
        popoverWindowID: UInt32,
        lx: Float,
        ly: Float,
        effectiveRelX: Float,
        effectiveRelY: Float,
        type: UInt8,
        button: UInt32 = 0,
        clickCount: UInt32 = 1
    ) {
        guard popoverWindowID != 0 else { return }
        let mods = stickyModifiers
        if type == 1 {
            dragTargetWindowID = popoverWindowID
            dragTargetRelX = effectiveRelX
            dragTargetRelY = effectiveRelY
        } else if type == 2 && dragTargetWindowID == popoverWindowID {
            dragTargetWindowID = 0
            dragTargetRelX = 0
            dragTargetRelY = 0
        }
        bridge.sendMouse(
            windowID: popoverWindowID,
            x: lx,
            y: ly,
            type: type,
            button: button,
            clickCount: clickCount,
            modifiers: mods
        )
    }

    func sendPopoverScrollDirect(
        popoverWindowID: UInt32,
        lx: Float,
        ly: Float,
        deltaX: Float,
        deltaY: Float,
        scrollPhase: UInt32 = 0,
        momentumPhase: UInt32 = 0
    ) {
        guard popoverWindowID != 0 else { return }
        bridge.sendScroll(
            windowID: popoverWindowID,
            x: lx,
            y: ly,
            deltaX: deltaX,
            deltaY: deltaY,
            isContinuous: true,
            modifiers: stickyModifiers,
            scrollPhase: scrollPhase,
            momentumPhase: momentumPhase
        )
    }

    func sendMouseNormalized(nx: CGFloat, ny: CGFloat, type: UInt8, button: UInt32 = 0, clickCount: UInt32 = 1) {
        let logical = currentLogicalSize()
        let rawPx = Float(nx * logical.width)
        let rawPy = Float(ny * logical.height)
        let px = Float(min(max(nx, 0), 1) * logical.width)
        let py = Float(min(max(ny, 0), 1) * logical.height)
        let mods = stickyModifiers

        // Keep active drag (type=3) and release (type=2) locked to the window where MOUSE_DOWN (type=1) began
        if (type == 3 || type == 2) && dragTargetWindowID != 0 {
            let targetID = dragTargetWindowID
            let lx: Float
            let ly: Float
            if targetID != activeWindowIDBox.value {
                lx = rawPx - dragTargetRelX
                ly = rawPy - dragTargetRelY
            } else {
                lx = px
                ly = py
            }
            if type == 2 {
                dragTargetWindowID = 0
                dragTargetRelX = 0
                dragTargetRelY = 0
            }
            bridge.sendMouse(
                windowID: targetID,
                x: lx,
                y: ly,
                type: type,
                button: button,
                clickCount: clickCount,
                modifiers: mods
            )
            return
        }

        // Hit-test topmost active popovers (kind == 2) first using unclamped rawPx/rawPy
        if let hitPopover = activePopovers.reversed().first(where: { pop in
            pop.width > 1 && pop.height > 1
                && rawPx >= pop.rel_x && rawPx <= pop.rel_x + pop.width
                && rawPy >= pop.rel_y && rawPy <= pop.rel_y + pop.height
        }) {
            let lx = rawPx - hitPopover.rel_x
            let ly = rawPy - hitPopover.rel_y
            if type == 1 {
                dragTargetWindowID = hitPopover.window_id
                dragTargetRelX = hitPopover.rel_x
                dragTargetRelY = hitPopover.rel_y
            }
            bridge.sendMouse(
                windowID: hitPopover.window_id,
                x: lx,
                y: ly,
                type: type,
                button: button,
                clickCount: clickCount,
                modifiers: mods
            )
            return
        }

        if type == 1 {
            dragTargetWindowID = activeWindowIDBox.value
            dragTargetRelX = 0
            dragTargetRelY = 0
        }
        sendMouseLogical(x: px, y: py, type: type, button: button, clickCount: clickCount, modifiers: mods)
    }

    func sendMouseLogical(
        x: Float,
        y: Float,
        type: UInt8,
        button: UInt32 = 0,
        clickCount: UInt32 = 1,
        modifiers: UInt32? = nil
    ) {
        let winID = activeWindowIDBox.value
        guard winID != 0 else { return }
        bridge.sendMouse(
            windowID: winID,
            x: x,
            y: y,
            type: type,
            button: button,
            clickCount: clickCount,
            modifiers: modifiers ?? stickyModifiers
        )
    }

    func sendScrollNormalized(
        nx: CGFloat,
        ny: CGFloat,
        deltaX: Float,
        deltaY: Float,
        scrollPhase: UInt32 = 0,
        momentumPhase: UInt32 = 0
    ) {
        let logical = currentLogicalSize()
        let rawPx = Float(nx * logical.width)
        let rawPy = Float(ny * logical.height)
        let px = Float(min(max(nx, 0), 1) * logical.width)
        let py = Float(min(max(ny, 0), 1) * logical.height)
        let mods = stickyModifiers

        if let hitPopover = activePopovers.reversed().first(where: { pop in
            pop.width > 1 && pop.height > 1
                && rawPx >= pop.rel_x && rawPx <= pop.rel_x + pop.width
                && rawPy >= pop.rel_y && py <= pop.rel_y + pop.height
        }) {
            bridge.sendScroll(
                windowID: hitPopover.window_id,
                x: rawPx - hitPopover.rel_x,
                y: rawPy - hitPopover.rel_y,
                deltaX: deltaX,
                deltaY: deltaY,
                isContinuous: true,
                modifiers: mods,
                scrollPhase: scrollPhase,
                momentumPhase: momentumPhase
            )
            return
        }

        sendScrollLogical(
            x: px,
            y: py,
            deltaX: deltaX,
            deltaY: deltaY,
            isContinuous: true,
            modifiers: mods,
            scrollPhase: scrollPhase,
            momentumPhase: momentumPhase
        )
    }

    func sendScrollLogical(
        x: Float,
        y: Float,
        deltaX: Float,
        deltaY: Float,
        isContinuous: Bool = true,
        modifiers: UInt32? = nil,
        scrollPhase: UInt32 = 0,
        momentumPhase: UInt32 = 0
    ) {
        let winID = activeWindowIDBox.value
        guard winID != 0 else { return }
        bridge.sendScroll(
            windowID: winID,
            x: x,
            y: y,
            deltaX: deltaX,
            deltaY: deltaY,
            isContinuous: isContinuous,
            modifiers: modifiers ?? stickyModifiers,
            scrollPhase: scrollPhase,
            momentumPhase: momentumPhase
        )
    }

    func toggleStickyModifier(_ bit: UInt32) {
        stickyModifiers ^= bit
    }

    func sendKeyTap(keyCode: UInt32, explicitModifiers: UInt32? = nil, isRepeat: Bool = false) {
        let winID = activeWindowIDBox.value
        guard winID != 0 else { return }
        let mods = explicitModifiers ?? stickyModifiers
        bridge.sendKey(windowID: winID, keyCode: keyCode, isDown: true, isRepeat: isRepeat, modifiers: mods)
        bridge.sendKey(windowID: winID, keyCode: keyCode, isDown: false, isRepeat: false, modifiers: mods)
        if !isRepeat && explicitModifiers == nil && stickyModifiers != 0 {
            stickyModifiers = 0
        }
    }

    func sendKeyEvent(keyCode: UInt32, isDown: Bool, isRepeat: Bool = false, explicitModifiers: UInt32? = nil) {
        let winID = activeWindowIDBox.value
        guard winID != 0 else { return }
        let mods = explicitModifiers ?? stickyModifiers
        bridge.sendKey(windowID: winID, keyCode: keyCode, isDown: isDown, isRepeat: isRepeat, modifiers: mods)
        if !isDown && explicitModifiers == nil && stickyModifiers != 0 {
            stickyModifiers = 0
        }
    }

    func sendTextCommit(_ text: String) {
        let winID = activeWindowIDBox.value
        guard winID != 0, !text.isEmpty else { return }
        bridge.sendTextCommit(windowID: winID, text: text)
    }

    /// Streams committed IME characters directly to the Mac without requiring a visible staging input box.
    func handleDirectIMEInput(_ rawText: String) {
        guard !rawText.isEmpty else { return }
        if stickyModifiers != 0, rawText.count == 1, let first = rawText.first,
           let (code, extraShift) = MacKeyCodes.asciiToKeyAndShift(first) {
            let mods = stickyModifiers | extraShift
            sendKeyTap(keyCode: code, explicitModifiers: mods)
            stickyModifiers = 0
            return
        }
        if rawText == " " {
            sendKeyTap(keyCode: MacKeyCodes.space)
            return
        }

        var buffer = ""
        func flushBuffer() {
            if !buffer.isEmpty {
                sendTextCommit(buffer)
                buffer.removeAll(keepingCapacity: true)
            }
        }

        for ch in rawText {
            switch ch {
            case "\r\n", "\n", "\r", "\u{0003}":
                flushBuffer()
                sendKeyTap(keyCode: MacKeyCodes.returnKey)
            case "\t":
                flushBuffer()
                sendKeyTap(keyCode: MacKeyCodes.tab)
            case "\u{0008}", "\u{007F}":
                flushBuffer()
                sendKeyTap(keyCode: MacKeyCodes.delete)
            default:
                buffer.append(ch)
            }
        }
        flushBuffer()
    }

    // MARK: - Clipboard & File Drop

    func pushLocalClipboardToHost(silent: Bool = false) {
        guard phase.isConnected else { return }
        let pb = UIPasteboard.general
        if let text = pb.string, !text.isEmpty {
            let hash = sha256Hex(Data(text.utf8))
            if silent && hash == lastSyncedClipHash { return }
            lastSyncedClipHash = hash
            bridge.sendClipboardText(hash: hash, text: text)
            if !silent {
                appendLog(L10n.f("vm.log_clip_sent_text", text.count))
            }
            return
        }
        if let img = pb.image, let pngData = img.pngData(), !pngData.isEmpty {
            let hash = sha256Hex(pngData)
            if silent && hash == lastSyncedClipHash { return }
            lastSyncedClipHash = hash
            bridge.sendClipboardImage(hash: hash, mimeType: "image/png", data: pngData)
            if !silent {
                appendLog(L10n.f("vm.log_clip_sent_img", pngData.count / 1024))
            }
        }
    }

    func handlePickedFile(url: URL) {
        let winID = activeWindowIDBox.value
        guard winID != 0 else {
            appendLog(L10n.t("vm.log_open_win_first"))
            return
        }
        let logical = currentLogicalSize()
        let x = Float(logical.width / 2.0)
        let y = Float(logical.height / 2.0)
        let uploadsDir = cachesDir.appendingPathComponent("uploads", isDirectory: true)
        let bridgeRef = bridge

        Task.detached(priority: .userInitiated) {
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
            }
            do {
                try FileManager.default.createDirectory(at: uploadsDir, withIntermediateDirectories: true)
                let filename = url.lastPathComponent.isEmpty ? "openuu-upload" : url.lastPathComponent
                let destURL = uploadsDir.appendingPathComponent("\(Int(Date().timeIntervalSince1970))-\(filename)")
                if FileManager.default.fileExists(atPath: destURL.path) {
                    try? FileManager.default.removeItem(at: destURL)
                }
                try FileManager.default.copyItem(at: url, to: destURL)
                let ok = bridgeRef.sendFileBlob(windowID: winID, x: x, y: y, fileURL: destURL)
                await MainActor.run { [weak self] in
                    self?.appendLog(ok ? L10n.f("vm.log_file_sent", filename) : L10n.f("vm.log_file_failed", filename))
                }
            } catch {
                await MainActor.run { [weak self] in
                    self?.appendLog(L10n.f("vm.log_file_read_err", error.localizedDescription))
                }
            }
        }
    }

    // MARK: - Device Book, WAN, Zoom & Viewport

    func probeDeviceBookOnline() {
        let queries = deviceBook.probeQueries()
        guard !queries.isEmpty else { return }
        bridge.probeDevicesOnline(queries)
    }

    func saveWanConfig(_ cfg: WanConfigModel) {
        let ok = bridge.setWanConfig(cfg)
        if ok {
            wanConfig = cfg
            refreshIdentityAndDeviceBook()
            appendLog(L10n.f("vm.log_wan_saved", cfg.coord_url))
        } else {
            appendLog(L10n.t("vm.log_wan_failed"))
        }
    }

    func removeTrustedPeer(deviceID: String) {
        if bridge.removeTrustedPeer(deviceID: deviceID) {
            refreshIdentityAndDeviceBook()
            appendLog(L10n.f("vm.log_revoked_trust", deviceID))
        }
    }

    func dismissNotificationBanner() {
        notificationBanner = nil
        bannerDismissTask?.cancel()
    }

    func clearLogs() {
        logs.removeAll()
    }

    func resetZoom() {
        canvasZoomScale = 1.0
        canvasZoomCommandScale = 1.0
        canvasResetToken += 1
    }

    func setZoomScale(_ targetScale: CGFloat) {
        let clamped = min(max(targetScale, 1.0), 5.0)
        canvasZoomScale = clamped
        canvasZoomCommandScale = clamped
        canvasZoomCommandToken += 1
    }

    func zoomIn() {
        setZoomScale((canvasZoomScale * 2.0).rounded() / 2.0 + 0.5)
    }

    func zoomOut() {
        setZoomScale((canvasZoomScale * 2.0).rounded() / 2.0 - 0.5)
    }

    func toggleVideoFitMode() {
        videoFitMode = (videoFitMode == .fit) ? .fill : .fit
        videoRenderer.setVideoFitMode(videoFitMode)
    }

    func requestOrientation(landscape: Bool, lockForE2E: Bool = false) {
        let targetMask: UIInterfaceOrientationMask = landscape ? .landscapeRight : .portrait
        OpenUUAppDelegate.forcedOrientationMask = lockForE2E ? targetMask : nil

        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let activeScene = scenes.first(where: { $0.activationState == .foregroundActive }) ?? scenes.first
        guard let windowScene = activeScene else { return }

        for window in windowScene.windows {
            window.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
        }

        let preferences = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: targetMask)
        windowScene.requestGeometryUpdate(preferences) { [weak self] error in
            Task { @MainActor [weak self] in
                self?.appendLog(L10n.f("vm.log_orientation_err", error.localizedDescription))
            }
        }
    }

    func updateViewportGeometry(size: CGSize, isImmersiveFullscreen: Bool) {
        let landscapeNow = size.width > size.height
        if isLandscape != landscapeNow {
            isLandscape = landscapeNow
        }
        if var cfg = e2eConfig,
           cfg.landscape,
           isImmersiveFullscreen,
           landscapeNow,
           !cfg.landscapeConfirmedLogged {
            cfg.landscapeConfirmedLogged = true
            e2eConfig = cfg
            writeE2ELog("E2E_IMMERSIVE_LANDSCAPE width=\(Int(size.width)) height=\(Int(size.height))")
        }
    }

    /// Reports the usable remote canvas size while anchoring aspect ratio across transient IME / keyboard dock height changes.
    func reportCanvasViewport(size: CGSize, isKeyboardOpen: Bool) {
        guard size.width > 120, size.height > 120 else { return }
        let landscapeNow = size.width > size.height
        let orientationChanged = (activeCanvasIsLandscape != landscapeNow)
        activeCanvasIsLandscape = landscapeNow

        if !isKeyboardOpen {
            if landscapeNow {
                stableLandscapeCanvasSize = size
            } else {
                stablePortraitCanvasSize = size
            }
            if phase.isConnected {
                syncMobileViewportToHost(force: false)
            }
        } else if orientationChanged && phase.isConnected {
            syncMobileViewportToHost(force: true)
        }
    }

    private func effectiveStableCanvasSize() -> CGSize {
        let useLandscape = followOrientationResize ? activeCanvasIsLandscape : false
        if useLandscape && stableLandscapeCanvasSize.width > 120 && stableLandscapeCanvasSize.height > 120 {
            return stableLandscapeCanvasSize
        }
        if !useLandscape && stablePortraitCanvasSize.width > 120 && stablePortraitCanvasSize.height > 120 {
            return stablePortraitCanvasSize
        }
        let screen = UIScreen.main.bounds.size
        let w = useLandscape ? max(screen.width, screen.height) : min(screen.width, screen.height)
        let h = useLandscape ? min(screen.width, screen.height) : max(screen.width, screen.height) - 86
        return CGSize(width: max(w, 320), height: max(h, 240))
    }

    private func syncFontZoomStateForWindow(_ windowID: UInt32) {
        guard windowID != 0,
              let app = remoteApps.first(where: { $0.windows.contains(where: { $0.window_id == windowID }) }) else {
            return
        }
        currentFontZoomOffset = app.zoom_steps
    }

    func adjustRemoteFontZoom(delta: Int32) {
        guard phase.isConnected, delta != 0 else { return }
        currentFontZoomOffset = min(max(currentFontZoomOffset + delta, -6), 10)
        syncMobileViewportToHost(force: true, fontZoomDelta: delta)
    }

    func resetRemoteFontZoom() {
        guard phase.isConnected else { return }
        let defaultSteps: Int32 = UIDevice.current.userInterfaceIdiom == .pad ? 0 : 2
        currentFontZoomOffset = defaultSteps
        syncMobileViewportToHost(
            force: true,
            fontZoomDelta: 0,
            hasDefaultZoomOverride: true,
            defaultZoomSteps: defaultSteps
        )
    }

    func syncMobileViewportToHost(
        force: Bool = false,
        targetWindowOverride: UInt32? = nil,
        fontZoomDelta: Int32 = 0,
        hasDefaultZoomOverride: Bool = false,
        defaultZoomSteps: Int32 = 2
    ) {
        guard phase.isConnected else { return }
        if isRemoteAndroidHost { return }

        let targetWin = targetWindowOverride ?? selectedWindowID
        let isFullDesktop = (targetWin == OpenUUConstants.fullDesktopWindowID)
        let targetBundle = remoteApps.first(where: { $0.windows.contains(where: { $0.window_id == targetWin }) })?.bundle_id ?? activeWindowBundleID
        let isExcluded = !targetBundle.isEmpty && layoutExcludedBundleIDs.contains(targetBundle)
        let shouldEnable = (windowLayoutMode == .snugAdaptive) && !isFullDesktop && !isExcluded
        let scale = Float(UIScreen.main.scale)
        let deviceKind = UIDevice.current.userInterfaceIdiom == .pad ? "tablet" : "phone"
        let graceSecs = UInt32(max(0, disconnectGracePreset.rawValue))

        if !shouldEnable {
            let disabledKey = "disabled:w=\(targetWin)"
            if force || lastSentViewportKey != disabledKey {
                lastSentViewportKey = disabledKey
                bridge.sendMobileViewport(
                    enabled: false,
                    canvasWidthPt: 0,
                    canvasHeightPt: 0,
                    devicePixelRatio: scale,
                    preferredBaseWidth: 0,
                    deviceKind: deviceKind,
                    targetWindowID: targetWin,
                    heightOverflowPolicy: heightOverflowPolicy.rawValue,
                    deferRestoreUntilDisconnect: deferRestoreUntilDisconnect,
                    hasDisconnectGraceOverride: true,
                    disconnectGraceSecs: graceSecs
                )
            }
            return
        }

        let canvas = effectiveStableCanvasSize()
        let preferredWidth = UInt32(estimatedRemoteLogicalWidthPt)

        let wInt = Int(canvas.width.rounded())
        let hInt = Int(canvas.height.rounded())
        let key = "en:\(wInt)x\(hInt):p=\(preferredWidth):w=\(targetWin):hp=\(heightOverflowPolicy.rawValue):dr=\(deferRestoreUntilDisconnect):gr=\(graceSecs)"
        if !force && fontZoomDelta == 0 && !hasDefaultZoomOverride && key == lastSentViewportKey {
            return
        }
        lastSentViewportKey = key
        bridge.sendMobileViewport(
            enabled: true,
            canvasWidthPt: Float(canvas.width),
            canvasHeightPt: Float(canvas.height),
            devicePixelRatio: scale,
            preferredBaseWidth: preferredWidth,
            deviceKind: deviceKind,
            targetWindowID: targetWin,
            fontZoomDelta: fontZoomDelta,
            hasDefaultZoomOverride: hasDefaultZoomOverride,
            defaultZoomSteps: defaultZoomSteps,
            heightOverflowPolicy: heightOverflowPolicy.rawValue,
            deferRestoreUntilDisconnect: deferRestoreUntilDisconnect,
            hasDisconnectGraceOverride: true,
            disconnectGraceSecs: graceSecs
        )
    }

    // MARK: - Bridge Event Handlers

    private func refreshLocalizedLinkBadge() {
        if phase.isConnected, !currentLinkMode.isEmpty {
            let label = localizedLinkModeLabel(currentLinkMode)
            linkBadge = linkRttMs > 0 ? "\(label) · \(linkRttMs)ms" : label
        } else if phase == .idle {
            statusMessage = L10n.t("vm.disconnected")
        }
        objectWillChange.send()
    }

    private func localizedLinkModeLabel(_ mode: String) -> String {
        if currentLinkTransport == "tailscale_system" { return "Tailscale" }
        switch mode {
        case "lan": return L10n.t("vm.link_lan")
        case "wan_direct": return L10n.t("vm.link_p2p")
        case "wan_relay": return L10n.t("vm.link_relay")
        default: return mode
        }
    }

    private func handleStatusMessage(_ msg: String) {
        let localized = L10n.translateCoreMessage(msg)
        statusMessage = localized
        appendLog(localized)

        if msg.hasPrefix("connected to host:") {
            let hostName = msg
                .replacingOccurrences(of: "connected to host:", with: "")
                .components(separatedBy: " (")
                .first?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? "Mac"
            connectingStartedAt = nil
            phase = .connected(hostName.isEmpty ? "Mac" : hostName)
            audioPlayer.setMuted(!remoteAudioEnabled)
            bridge.sendAudioControl(enabled: remoteAudioEnabled, muteHost: muteHostAudio)
            syncStreamQualityToHost(force: true)
            refreshIdentityAndDeviceBook()
            let remoteDevID = identity?.trusted_peers.first?.device_id ?? ""
            if !lastConnectedTarget.isEmpty {
                deviceBook.recordConnectedHost(
                    remoteName: hostName,
                    remoteDeviceID: remoteDevID,
                    target: lastConnectedTarget,
                    port: lastConnectedPort,
                    passwordUsed: lastConnectedPin
                )
            }
            bridge.requestAppList()
            selectedTab = .remote
            if e2eConfig != nil {
                writeE2ELog("E2E_CONNECTED host=\(hostName) raw=\(msg)")
            }
            if autoOpenDesktopOnConnect {
                autoOpenDesktopOnConnect = false
                openFullDesktop()
            }
        } else if msg.hasPrefix("connect failed:") {
            let rawReason = msg.replacingOccurrences(of: "connect failed:", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
            let reason = L10n.translateCoreMessage(rawReason)
            resetSessionState()
            connectingStartedAt = nil
            lastConnectWasAuthRejected = rawReason.contains("设备代码不存在或访问密码错误")
            phase = .error(reason)
            if e2eConfig != nil {
                writeE2ELog("E2E_CONNECT_FAILED reason=\(rawReason)")
            }
        } else if msg.contains("disconnected") {
            resetSessionState()
            connectingStartedAt = nil
            phase = .idle
            if e2eConfig != nil {
                writeE2ELog("E2E_DISCONNECTED raw=\(msg)")
            }
        } else if phase.isConnecting {
            phase = .connecting(localized)
        }
    }

    private func handleControlEvent(_ evt: ControlEventMessage) {
        switch evt.type {
        case "link_quality":
            let mode = evt.link_mode ?? "lan"
            let rtt = evt.rtt_ms ?? 0
            if let peerOS = evt.peer_os?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
               !peerOS.isEmpty,
               peerOS != remotePeerOS {
                remotePeerOS = peerOS
                if !userOverrodeTouchModeInSession {
                    if peerOS == "android" {
                        touchMode = .directTouch
                    } else {
                        let saved = UserDefaults.standard.string(forKey: "openuu.ios.defaultTouchMode") ?? TouchControlMode.snugTouch.rawValue
                        touchMode = TouchControlMode(rawValue: saved) ?? .snugTouch
                    }
                }
                if peerOS != "android" && touchMode == .snugTouch {
                    syncMobileViewportToHost(force: true)
                }
            }
            currentLinkMode = mode
            currentLinkTransport = evt.link_transport
            linkRttMs = rtt
            videoRenderer.setWanJitterMode(mode != "lan")
            let label = localizedLinkModeLabel(mode)
            linkBadge = rtt > 0 ? "\(label) · \(rtt)ms" : label
            if streamQualityPreset == .auto {
                syncStreamQualityToHost(force: false)
            }

        case "list_apps_resp":
            let apps = evt.apps ?? []
            remoteApps = apps
            syncFontZoomStateForWindow(selectedWindowID)
            decodeAppIcons(apps)
            if e2eConfig != nil {
                writeE2ELog("E2E_LIST_APPS_RESP list_apps_resp count=\(apps.count)")
                if var cfg = e2eConfig, !cfg.openedApp {
                    let targetBundle = cfg.appBundleID.isEmpty
                        ? (cfg.autoTest ? "com.tencent.xinWeChat" : "")
                        : cfg.appBundleID
                    if !targetBundle.isEmpty {
                        cfg.openedApp = true
                        e2eConfig = cfg
                        selectedTab = .remote
                        writeE2ELog("E2E_OPENING_APP bundle_id=\(targetBundle)")
                        openRemoteApp(bundleID: targetBundle, appName: targetBundle)
                    }
                }
            }

        case "window_topology":
            handleWindowTopology(evt.windows ?? [])

        case "cursor":
            if let kind = evt.kind, !kind.isEmpty {
                cursorKind = kind
            }

        case "clipboard_sync":
            let hash = evt.content_hash ?? ""
            guard hash.isEmpty || hash != lastSyncedClipHash else { return }
            let clipKind = evt.clip_kind ?? 0
            if clipKind == 0, let text = evt.text, !text.isEmpty {
                lastSyncedClipHash = hash.isEmpty ? sha256Hex(Data(text.utf8)) : hash
                UIPasteboard.general.string = text
                appendLog(L10n.f("vm.log_clip_recv_text", text.count))
            } else if clipKind == 1, let b64 = evt.image_b64,
                      let imgData = Data(base64Encoded: b64, options: .ignoreUnknownCharacters),
                      let image = UIImage(data: imgData) {
                lastSyncedClipHash = hash.isEmpty ? sha256Hex(imgData) : hash
                UIPasteboard.general.image = image
                appendLog(L10n.f("vm.log_clip_recv_img", imgData.count / 1024))
            }

        case "notification":
            let bid = evt.app_bundle_id ?? ""
            let fallbackTitle = remoteApps.first(where: { $0.bundle_id == bid })?.name ?? bid
            let banner = RemoteNotificationBanner(
                appBundleID: bid,
                title: (evt.title?.isEmpty == false ? evt.title! : fallbackTitle),
                subtitle: evt.subtitle ?? "",
                body: evt.body ?? ""
            )
            notificationBanner = banner
            bannerDismissTask?.cancel()
            bannerDismissTask = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(3200))
                if !Task.isCancelled, self?.notificationBanner?.id == banner.id {
                    self?.notificationBanner = nil
                }
            }

        case "badge_update":
            if let bid = evt.app_bundle_id, let badge = evt.badge_text {
                appendLog(L10n.f("vm.log_badge_update", bid, badge))
            }

        case "file_drop":
            if let path = evt.local_path, !path.isEmpty {
                appendLog(L10n.f("vm.log_file_recv", path))
            }

        default:
            break
        }
    }

    private func handleWindowTopology(_ windows: [WindowTopologyItem]) {
        remoteWindows = windows
        if e2eConfig != nil {
            let ids = windows.map { String($0.window_id) }.joined(separator: ",")
            writeE2ELog("E2E_WINDOW_TOPOLOGY window_topology ids=\(ids)")
        }

        let normals = windows.filter { $0.kind != 2 }
        let newlyOpened = normals.filter { !knownNormalWindowIDs.contains($0.window_id) }
        let hadPrior = hadPriorTopology && !knownNormalWindowIDs.isEmpty

        knownNormalWindowIDs = Set(normals.map(\.window_id))
        if !normals.isEmpty {
            hadPriorTopology = true
        }

        let curSelected = selectedWindowID
        if pendingFullDesktopSelect, let fullDesk = normals.first(where: { $0.window_id == OpenUUConstants.fullDesktopWindowID }) {
            pendingFullDesktopSelect = false
            userPausedAtLauncherBox.value = false
            if curSelected != 0 && curSelected != fullDesk.window_id && normals.contains(where: { $0.window_id == curSelected }) {
                windowHistory.removeAll { $0 == curSelected }
                windowHistory.append(curSelected)
            }
            selectWindow(fullDesk.window_id)
            proactiveTabRevealTick += 1
        } else if hadPrior, let targetNew = newlyOpened.last {
            userPausedAtLauncherBox.value = false
            if curSelected != 0 && curSelected != targetNew.window_id && normals.contains(where: { $0.window_id == curSelected }) {
                windowHistory.removeAll { $0 == curSelected }
                windowHistory.append(curSelected)
            }
            selectWindow(targetNew.window_id)
            showWindowSwitchNotice(L10n.f("vm.notice_new_window", targetNew.displayTitle))
            proactiveTabRevealTick += 1
        } else if !normals.isEmpty && ((curSelected == 0 && !userPausedAtLauncherBox.value) || (curSelected != 0 && !normals.contains(where: { $0.window_id == curSelected }))) {
            var fallback: WindowTopologyItem?
            while let prevID = windowHistory.popLast() {
                if let match = normals.first(where: { $0.window_id == prevID }) {
                    fallback = match
                    break
                }
            }
            let chosen = fallback ?? normals.first(where: { $0.kind == 0 }) ?? normals[0]
            selectWindow(chosen.window_id)
        } else if normals.isEmpty && curSelected != 0 {
            userPausedAtLauncherBox.value = false
            activeWindowIDBox.value = 0
            selectedWindowID = 0
            showAppLauncher = true
            videoRenderer.resetStream(resetDecodedCounter: true)
        }

        recomputeWindowBuckets(allWindows: windows, selectedID: selectedWindowID)
    }

    private func showWindowSwitchNotice(_ text: String) {
        windowSwitchNotice = text
        windowNoticeTask?.cancel()
        windowNoticeTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(2400))
            if !Task.isCancelled {
                self?.windowSwitchNotice = nil
            }
        }
    }

    private func decodeAppIcons(_ apps: [RemoteAppSummary]) {
        let existing = Set(appIcons.keys)
        let pending: [(String, String)] = apps.compactMap { app in
            guard !existing.contains(app.bundle_id),
                  let b64 = app.icon_png_b64, !b64.isEmpty else { return nil }
            return (app.bundle_id, b64)
        }
        guard !pending.isEmpty else { return }

        Task.detached(priority: .utility) {
            var decoded: [(String, UIImage)] = []
            for (bid, b64) in pending {
                if let raw = Data(base64Encoded: b64, options: .ignoreUnknownCharacters),
                   let img = UIImage(data: raw) {
                    decoded.append((bid, img))
                }
            }
            guard !decoded.isEmpty else { return }
            await MainActor.run { [weak self] in
                guard let self else { return }
                for (bid, img) in decoded {
                    self.appIcons[bid] = img
                }
            }
        }
    }

    // MARK: - Automated E2E Test Harness

    private func checkAndStartE2EIfConfigured() {
        let env = ProcessInfo.processInfo.environment
        let args = CommandLine.arguments

        func argValue(_ flag: String) -> String? {
            for (idx, arg) in args.enumerated() {
                if arg == flag, idx + 1 < args.count { return args[idx + 1] }
                if arg.hasPrefix(flag + "=") { return String(arg.dropFirst(flag.count + 1)) }
            }
            return nil
        }

        func boolFlag(_ flag: String, envKey: String) -> Bool {
            if let val = argValue(flag) {
                let low = val.lowercased()
                return low == "1" || low == "true" || low == "yes"
            }
            if args.contains(flag) { return true }
            if let raw = env[envKey] {
                let low = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                return low == "1" || low == "true" || low == "yes"
            }
            return false
        }

        let target = (argValue("--e2e-target") ?? env["OPENUU_E2E_TARGET"] ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty else { return }

        let pin = (argValue("--e2e-pin") ?? env["OPENUU_E2E_PIN"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let appBundle = (argValue("--e2e-app") ?? env["OPENUU_E2E_APP"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let autoTest = boolFlag("--e2e-autotest", envKey: "OPENUU_E2E_AUTOTEST")
        let landscape = boolFlag("--e2e-landscape", envKey: "OPENUU_E2E_LANDSCAPE")

        try? "".write(to: e2eLogURL, atomically: true, encoding: .utf8)
        e2eConfig = E2EConfig(target: target, pin: pin, appBundleID: appBundle, autoTest: autoTest, landscape: landscape)
        showDebugHUD = true
        selectedTab = .remote
        targetInput = target
        pinInput = pin

        writeE2ELog("E2E_START target=\(target) app=\(appBundle) autotest=\(autoTest) landscape=\(landscape) log=\(e2eLogURL.path)")
        connectSmart(target: target, port: OpenUUConstants.defaultPort, pin: pin)
    }

    private func handleDecodedFramesProgress(_ telemetry: VideoStreamTelemetry) {
        guard var cfg = e2eConfig, telemetry.decodedFrames >= 5 else { return }

        if !cfg.decodedMilestoneLogged {
            cfg.decodedMilestoneLogged = true
            e2eConfig = cfg
            writeE2ELog("E2E_DECODED decoded_frames=\(telemetry.decodedFrames) codec=\(telemetry.codecName) fps=\(telemetry.fps) size=\(telemetry.encodedWidth)x\(telemetry.encodedHeight)")
        }

        if cfg.landscape && !cfg.landscapeRequested && !cfg.autoTest {
            cfg.landscapeRequested = true
            e2eConfig = cfg
            writeE2ELog("E2E_LANDSCAPE_REQUESTED")
            requestOrientation(landscape: true, lockForE2E: true)
        }

        guard cfg.autoTest && !cfg.autoTestSent else { return }
        cfg.autoTestSent = true
        e2eConfig = cfg

        let framesAtTrigger = telemetry.decodedFrames
        let winID = activeWindowIDBox.value
        let shouldRotateLandscape = cfg.landscape
        writeE2ELog("E2E_DISPATCHING_AUTOTEST win_id=\(winID) decoded_frames=\(framesAtTrigger)")

        Task { [weak self] in
            guard let self else { return }
            self.sendMouseLogical(x: 480, y: 300, type: 0, button: 0, clickCount: 0, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(30))
            self.sendMouseLogical(x: 480, y: 300, type: 1, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(30))
            self.sendMouseLogical(x: 480, y: 300, type: 2, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(40))

            self.sendMouseLogical(x: 320, y: 240, type: 0, button: 0, clickCount: 0, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(20))
            self.sendMouseLogical(x: 320, y: 240, type: 1, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(25))
            self.sendMouseLogical(x: 380, y: 265, type: 3, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(25))
            self.sendMouseLogical(x: 440, y: 290, type: 3, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(25))
            self.sendMouseLogical(x: 440, y: 290, type: 2, button: 0, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(40))

            self.sendMouseLogical(x: 520, y: 310, type: 0, button: 1, clickCount: 0, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(20))
            self.sendMouseLogical(x: 520, y: 310, type: 1, button: 1, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(25))
            self.sendMouseLogical(x: 520, y: 310, type: 2, button: 1, clickCount: 1, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(40))

            self.sendScrollLogical(x: 480, y: 300, deltaX: 0, deltaY: -120, isContinuous: true, modifiers: 0)
            try? await Task.sleep(for: .milliseconds(40))
            self.sendTextCommit("你好，OpenUU iOS 端！")
            try? await Task.sleep(for: .milliseconds(40))
            self.sendKeyTap(keyCode: MacKeyCodes.c, explicitModifiers: MacModifiers.command)
            try? await Task.sleep(for: .milliseconds(40))

            self.lastSyncedClipHash = "ios-e2e-clip-1"
            self.bridge.sendClipboardText(hash: "ios-e2e-clip-1", text: "Hello from iOS E2E")

            let finalFrames = max(framesAtTrigger, self.videoTelemetry.decodedFrames)
            self.writeE2ELog("E2E_ALL_SENT decoded_frames=\(finalFrames)")

            if shouldRotateLandscape {
                try? await Task.sleep(for: .milliseconds(400))
                self.e2eConfig?.landscapeRequested = true
                self.writeE2ELog("E2E_LANDSCAPE_REQUESTED")
                self.requestOrientation(landscape: true, lockForE2E: true)
            }
        }
    }

    private func writeE2ELog(_ line: String) {
        let formatted = "[OpenUUE2E] \(line)"
        print(formatted)
        fflush(stdout)
        appendLog(formatted)

        let payload = (formatted + "\n").data(using: .utf8) ?? Data()
        if FileManager.default.fileExists(atPath: e2eLogURL.path),
           let handle = try? FileHandle(forWritingTo: e2eLogURL) {
            defer { try? handle.close() }
            _ = try? handle.seekToEnd()
            try? handle.write(contentsOf: payload)
        } else {
            try? payload.write(to: e2eLogURL, options: .atomic)
        }
    }

    // MARK: - Helpers

    func appendLog(_ line: String) {
        let df = DateFormatter()
        df.dateFormat = "HH:mm:ss"
        let entry = "[\(df.string(from: Date()))] \(line)"
        logs.append(entry)
        if logs.count > Self.maxLogs {
            logs.removeFirst(logs.count - Self.maxLogs)
        }
    }

    private func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }
}
