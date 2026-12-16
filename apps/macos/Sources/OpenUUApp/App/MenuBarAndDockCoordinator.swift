import AppKit
import Carbon
import Combine
import Foundation
import SwiftUI

/// Pure, testable preference model governing OpenUU's macOS menu bar extra and Dock icon visibility.
///
/// Invariant: `showMenuBarIcon || !hideDockInBackground`
/// OpenUU never allows both the menu bar item and the Dock icon to be hidden simultaneously,
/// ensuring the user always has a visible entry point when all windows are closed.
struct BackgroundPresencePreferences: Equatable {
    static let showMenuBarIconKey = "openuu.ui.showMenuBarIcon"
    static let hideDockInBackgroundKey = "openuu.ui.hideDockInBackground"

    private(set) var showMenuBarIcon: Bool
    private(set) var hideDockInBackground: Bool

    init(showMenuBarIcon: Bool = true, hideDockInBackground: Bool = false) {
        if hideDockInBackground {
            self.showMenuBarIcon = true
            self.hideDockInBackground = true
        } else {
            self.showMenuBarIcon = showMenuBarIcon
            self.hideDockInBackground = false
        }
    }

    /// Updates menu bar icon visibility while preserving the mutual-exclusion invariant:
    /// turning off the menu bar icon automatically disables `hideDockInBackground` so the Dock icon stays visible.
    func settingShowMenuBarIcon(_ enabled: Bool) -> BackgroundPresencePreferences {
        if enabled {
            return BackgroundPresencePreferences(
                showMenuBarIcon: true,
                hideDockInBackground: hideDockInBackground
            )
        } else {
            return BackgroundPresencePreferences(
                showMenuBarIcon: false,
                hideDockInBackground: false
            )
        }
    }

    /// Updates background Dock hiding while preserving the mutual-exclusion invariant:
    /// enabling `hideDockInBackground` automatically turns on `showMenuBarIcon`.
    func settingHideDockInBackground(_ enabled: Bool) -> BackgroundPresencePreferences {
        if enabled {
            return BackgroundPresencePreferences(
                showMenuBarIcon: true,
                hideDockInBackground: true
            )
        } else {
            return BackgroundPresencePreferences(
                showMenuBarIcon: showMenuBarIcon,
                hideDockInBackground: false
            )
        }
    }

    func desiredActivationPolicy(
        hasOpenUserWindows: Bool,
        menuBarAvailable: Bool = true
    ) -> NSApplication.ActivationPolicy {
        guard hideDockInBackground, showMenuBarIcon, menuBarAvailable else {
            return .regular
        }
        return hasOpenUserWindows ? .regular : .accessory
    }

    static func load(from defaults: UserDefaults = .standard) -> BackgroundPresencePreferences {
        let rawShowMenuBar = (defaults.object(forKey: showMenuBarIconKey) as? Bool) ?? true
        let rawHideDock = defaults.bool(forKey: hideDockInBackgroundKey)
        let prefs = BackgroundPresencePreferences(
            showMenuBarIcon: rawShowMenuBar,
            hideDockInBackground: rawHideDock
        )
        if prefs.showMenuBarIcon != rawShowMenuBar || prefs.hideDockInBackground != rawHideDock {
            prefs.save(to: defaults)
        }
        return prefs
    }

    func save(to defaults: UserDefaults = .standard) {
        defaults.set(showMenuBarIcon, forKey: Self.showMenuBarIconKey)
        defaults.set(hideDockInBackground, forKey: Self.hideDockInBackgroundKey)
    }
}

/// Detects whether the current process was launched automatically at login (via `SMAppService.mainApp`
/// AppleEvent or LaunchAgent CLI flag) versus interactively opened by the user.
enum LaunchOriginDetector {
    static let launchedAtLoginFlag = "--launched-at-login"
    static let backgroundFlag = "--background"
    /// Standard macOS AppleEvent launch property codes (`'lgit'` = `kAELaunchedAsLogInItem`, `'noui'` = `kAELaunchedWithoutUI`).
    static let aeLaunchedAsLogInItem: FourCharCode = 0x6c67_6974
    static let aeLaunchedWithoutUI: FourCharCode = 0x6e6f_7569

    private static let loginItemLock = NSLock()
    private nonisolated(unsafe) static var cachedAppleEventLoginLaunch = false

    /// Records whether macOS delivered `kAEOpenApplication` with `kAELaunchedAsLogInItem` (`'lgit'`)
    /// or `kAELaunchedWithoutUI` (`'noui'`). Safe to call from `applicationWillFinishLaunching` and `didFinishLaunching`.
    static func captureCurrentAppleEventIfLoginLaunch() {
        guard let event = NSAppleEventManager.shared().currentAppleEvent else { return }
        if isLoginItemOpenAppleEvent(event) {
            loginItemLock.lock()
            cachedAppleEventLoginLaunch = true
            loginItemLock.unlock()
        }
    }

    static func isLoginItemOpenAppleEvent(_ event: NSAppleEventDescriptor) -> Bool {
        guard event.eventClass == AEEventClass(kCoreEventClass),
              event.eventID == AEEventID(kAEOpenApplication),
              let prop = event.paramDescriptor(forKeyword: AEKeyword(keyAEPropData)) else {
            return false
        }
        let code = prop.enumCodeValue
        return code == aeLaunchedAsLogInItem || code == aeLaunchedWithoutUI
    }

    static func hasBackgroundLaunchFlag(arguments: [String] = CommandLine.arguments) -> Bool {
        arguments.contains(launchedAtLoginFlag) || arguments.contains(backgroundFlag)
    }

    static func wasLaunchedAsLoginOrBackground(arguments: [String] = CommandLine.arguments) -> Bool {
        captureCurrentAppleEventIfLoginLaunch()
        loginItemLock.lock()
        let fromAE = cachedAppleEventLoginLaunch
        loginItemLock.unlock()
        return fromAE || hasBackgroundLaunchFlag(arguments: arguments)
    }

    static func shouldStartSilentlyInBackground(
        prefs: BackgroundPresencePreferences,
        arguments: [String] = CommandLine.arguments,
        isLoginItemAppleEvent: Bool? = nil
    ) -> Bool {
        guard prefs.hideDockInBackground && prefs.showMenuBarIcon else {
            return false
        }
        let aeLogin = isLoginItemAppleEvent ?? {
            captureCurrentAppleEventIfLoginLaunch()
            loginItemLock.lock()
            defer { loginItemLock.unlock() }
            return cachedAppleEventLoginLaunch
        }()
        return aeLogin || hasBackgroundLaunchFlag(arguments: arguments)
    }
}

enum MenuBarHostVisualState: Equatable {
    case stopped
    case waiting
    case connected

    static func resolve(isHostRunning: Bool, hasActiveHostClient: Bool) -> MenuBarHostVisualState {
        guard isHostRunning else { return .stopped }
        return hasActiveHostClient ? .connected : .waiting
    }
}

@MainActor
final class MenuBarAndDockCoordinator: NSObject, NSMenuDelegate {
    static let shared = MenuBarAndDockCoordinator()

    private weak var state: AppState?
    private var statusItem: NSStatusItem?
    private let statusMenu = NSMenu()
    private var cancellables: Set<AnyCancellable> = []
    private var didInstallWindowObservers = false
    private var lastVisualState: MenuBarHostVisualState?
    private var lastHasOpenUserWindows: Bool?
    private var cachedSilhouetteMask: NSImage?

    private override init() {
        super.init()
        statusMenu.delegate = self
        statusMenu.autoenablesItems = false
    }

    func configure(state: AppState) {
        self.state = state
        cancellables.removeAll()
        installWindowObserversIfNeeded()

        state.$showMenuBarIcon
            .combineLatest(state.$hideDockInBackground)
            .receive(on: RunLoop.main)
            .sink { [weak self] _, _ in
                self?.syncStatusItemAndActivationPolicy()
            }
            .store(in: &cancellables)

        state.$isHostRunning
            .combineLatest(state.$hasActiveHostClient, state.$myFormattedDeviceCode)
            .receive(on: RunLoop.main)
            .sink { [weak self] _, _, _ in
                self?.refreshStatusItemAppearance()
            }
            .store(in: &cancellables)

        NotificationCenter.default.publisher(for: .openuuLanguageDidChange)
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.refreshStatusItemAppearance(force: true)
            }
            .store(in: &cancellables)

        syncStatusItemAndActivationPolicy()
    }

    /// Ensures the application switches to `.regular` immediately before surfacing a window
    /// so macOS grants key-window focus and renders the main menu bar without delay.
    func prepareForShowingWindow() {
        if NSApp.activationPolicy() != .regular {
            NSApp.setActivationPolicy(.regular)
        }
        if NSApp.isHidden {
            NSApp.unhide(nil)
        }
    }

    func syncStatusItemAndActivationPolicy() {
        guard let state else { return }
        let prefs = state.backgroundPresencePrefs

        if prefs.showMenuBarIcon {
            ensureStatusItemInstalled()
            refreshStatusItemAppearance(force: true)
        } else {
            removeStatusItem()
        }

        reconcileActivationPolicy()
    }

    func reconcileActivationPolicy(excludingClosingWindow closingWindow: NSWindow? = nil) {
        guard let state else { return }
        let prefs = state.backgroundPresencePrefs
        let hasWindows = Self.hasOpenUserWindows(excluding: closingWindow)
        if lastHasOpenUserWindows != hasWindows {
            lastHasOpenUserWindows = hasWindows
            state.handleUserWindowVisibilityChanged(hasOpenWindows: hasWindows)
        }
        let targetPolicy = prefs.desiredActivationPolicy(
            hasOpenUserWindows: hasWindows,
            menuBarAvailable: statusItem != nil
        )
        if NSApp.activationPolicy() != targetPolicy {
            NSApp.setActivationPolicy(targetPolicy)
            OpenUULogger.shared.debug(
                "UI",
                "activationPolicy -> \(targetPolicy == .regular ? "regular" : "accessory") (openWindows=\(hasWindows), hideDock=\(prefs.hideDockInBackground))"
            )
        }
    }

    static func hasOpenUserWindows(excluding closingWindow: NSWindow? = nil) -> Bool {
        NSApp.windows.contains { win in
            guard win !== closingWindow else { return false }
            let isManagedWindow = (win is RemoteProxyNSWindow)
                || (win.identifier == MainPanelCoordinator.mainPanelWindowIdentifier)
            guard isManagedWindow else { return false }
            return win.isVisible || win.isMiniaturized
        }
    }

    // MARK: - Status Item Lifecycle & Rendering

    private func ensureStatusItemInstalled() {
        guard statusItem == nil else { return }
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        item.menu = statusMenu
        if let button = item.button {
            button.imagePosition = .imageOnly
            button.imageScaling = .scaleProportionallyDown
        }
        statusItem = item
        lastVisualState = nil
        OpenUULogger.shared.info("MENUBAR", "Status bar item installed")
    }

    private func removeStatusItem() {
        guard let item = statusItem else { return }
        NSStatusBar.system.removeStatusItem(item)
        statusItem = nil
        lastVisualState = nil
        OpenUULogger.shared.info("MENUBAR", "Status bar item removed")
    }

    private func refreshStatusItemAppearance(force: Bool = false) {
        guard let state, let button = statusItem?.button else { return }
        let visual = MenuBarHostVisualState.resolve(
            isHostRunning: state.isHostRunning,
            hasActiveHostClient: state.hasActiveHostClient
        )
        let tip = statusTooltip(for: visual, state: state)
        if button.toolTip != tip {
            button.toolTip = tip
            button.setAccessibilityLabel(tip)
        }

        if force || lastVisualState != visual {
            lastVisualState = visual
            button.image = makeStatusBarImage(for: visual)
        }
    }

    private func statusTooltip(for visual: MenuBarHostVisualState, state: AppState) -> String {
        switch visual {
        case .stopped:
            return L10n.t("menubar.tooltip_stopped")
        case .waiting:
            if !state.myRawDeviceCode.isEmpty {
                return "\(L10n.t("menubar.tooltip_waiting")) (\(state.myFormattedDeviceCode))"
            }
            return L10n.t("menubar.tooltip_waiting")
        case .connected:
            return L10n.t("menubar.tooltip_connected")
        }
    }

    private func silhouetteMaskImage() -> NSImage {
        if let cached = cachedSilhouetteMask {
            return cached
        }
        let src = IconCompositor.brandMarkIcon
        let ptSize: CGFloat = 18
        let pxSize = 36
        if let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: pxSize,
            pixelsHigh: pxSize,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) {
            rep.size = NSSize(width: ptSize, height: ptSize)
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
            NSGraphicsContext.current?.imageInterpolation = .high
            let dst = NSRect(x: 0.5, y: 0.5, width: ptSize - 1.0, height: ptSize - 1.0)
            src.draw(in: dst, from: .zero, operation: .copy, fraction: 1.0)
            NSColor.white.setFill()
            NSRect(x: 0, y: 0, width: ptSize, height: ptSize).fill(using: .sourceIn)
            NSGraphicsContext.restoreGraphicsState()

            let mask = NSImage(size: NSSize(width: ptSize, height: ptSize))
            mask.addRepresentation(rep)
            cachedSilhouetteMask = mask
            return mask
        }
        return src
    }

    private func makeStatusBarImage(for visual: MenuBarHostVisualState) -> NSImage {
        let mask = silhouetteMaskImage()
        let size = NSSize(width: 18, height: 18)
        let img = NSImage(size: size, flipped: false) { rect in
            guard let ctx = NSGraphicsContext.current?.cgContext else { return false }

            // Draw monochrome chameleon mark inside an isolated transparency layer so tinting
            // never bleeds into the menu bar background.
            ctx.saveGState()
            ctx.beginTransparencyLayer(auxiliaryInfo: nil)
            mask.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1.0)
            let markAlpha: CGFloat = (visual == .stopped) ? 0.52 : 0.95
            NSColor.labelColor.withAlphaComponent(markAlpha).setFill()
            rect.fill(using: .sourceIn)
            ctx.endTransparencyLayer()
            ctx.restoreGState()

            // Overlay crisp status indicator dot in the bottom-right corner with a transparent cutout ring.
            switch visual {
            case .stopped:
                break
            case .waiting:
                let cutoutRect = NSRect(x: 11.0, y: 0.4, width: 6.6, height: 6.6)
                NSBezierPath(ovalIn: cutoutRect).fillWithOperation(.destinationOut)
                let dotRect = cutoutRect.insetBy(dx: 1.1, dy: 1.1)
                NSColor.systemGreen.setFill()
                NSBezierPath(ovalIn: dotRect).fill()
            case .connected:
                let cutoutRect = NSRect(x: 10.4, y: 0.2, width: 7.2, height: 7.2)
                NSBezierPath(ovalIn: cutoutRect).fillWithOperation(.destinationOut)
                let ringRect = cutoutRect.insetBy(dx: 0.9, dy: 0.9)
                NSColor.systemBlue.setFill()
                NSBezierPath(ovalIn: ringRect).fill()
                let innerHighlight = ringRect.insetBy(dx: 1.65, dy: 1.65)
                NSColor.white.withAlphaComponent(0.92).setFill()
                NSBezierPath(ovalIn: innerHighlight).fill()
            }
            return true
        }
        img.isTemplate = false
        return img
    }

    // MARK: - NSMenuDelegate

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        guard let state else { return }
        if state.isHostRunning {
            state.refreshIdentitySnapshot(syncWanFields: false)
        }

        let visual = MenuBarHostVisualState.resolve(
            isHostRunning: state.isHostRunning,
            hasActiveHostClient: state.hasActiveHostClient
        )

        // 1. Live Host Status Header
        let statusTitle: String
        let dotColor: NSColor
        switch visual {
        case .stopped:
            statusTitle = L10n.t("menubar.status_stopped")
            dotColor = .secondaryLabelColor
        case .waiting:
            statusTitle = L10n.t("menubar.status_waiting")
            dotColor = .systemGreen
        case .connected:
            statusTitle = L10n.t("menubar.status_connected")
            dotColor = .systemBlue
        }
        let statusItemRow = NSMenuItem(title: statusTitle, action: nil, keyEquivalent: "")
        statusItemRow.isEnabled = false
        statusItemRow.image = Self.makeMenuDotImage(color: dotColor)
        menu.addItem(statusItemRow)

        // 2. Quick-Copy Device Code (when available)
        if !state.myRawDeviceCode.isEmpty {
            let codeItem = NSMenuItem(
                title: L10n.f("menubar.copy_device_code", state.myFormattedDeviceCode),
                action: #selector(handleCopyDeviceCode),
                keyEquivalent: ""
            )
            codeItem.target = self
            menu.addItem(codeItem)
        }

        menu.addItem(.separator())

        // 3. Open Main Window
        let openItem = NSMenuItem(
            title: L10n.t("menu.open_main_panel"),
            action: #selector(handleOpenMainWindow),
            keyEquivalent: "0"
        )
        openItem.keyEquivalentModifierMask = [.command]
        openItem.target = self
        menu.addItem(openItem)

        // 4. Start / Stop Host Service
        let toggleHostTitle = state.isHostRunning
            ? L10n.t("menubar.stop_host")
            : L10n.t("menubar.start_host")
        let toggleHostItem = NSMenuItem(
            title: toggleHostTitle,
            action: #selector(handleToggleHost),
            keyEquivalent: ""
        )
        toggleHostItem.target = self
        menu.addItem(toggleHostItem)

        // 5. Open General Settings
        let settingsItem = NSMenuItem(
            title: L10n.t("menubar.open_settings"),
            action: #selector(handleOpenSettings),
            keyEquivalent: ","
        )
        settingsItem.keyEquivalentModifierMask = [.command]
        settingsItem.target = self
        menu.addItem(settingsItem)

        menu.addItem(.separator())

        // 6. Quit OpenUU
        let quitItem = NSMenuItem(
            title: L10n.t("menubar.quit"),
            action: #selector(handleQuit),
            keyEquivalent: "q"
        )
        quitItem.keyEquivalentModifierMask = [.command]
        quitItem.target = self
        menu.addItem(quitItem)
    }

    private static func makeMenuDotImage(color: NSColor) -> NSImage {
        let size = NSSize(width: 10, height: 10)
        return NSImage(size: size, flipped: false) { rect in
            color.setFill()
            NSBezierPath(ovalIn: rect.insetBy(dx: 1.5, dy: 1.5)).fill()
            return true
        }
    }

    // MARK: - Menu Actions

    @objc private func handleCopyDeviceCode() {
        state?.copyMyDeviceCode()
    }

    @objc private func handleOpenMainWindow() {
        MainPanelCoordinator.shared.showMainPanel(isAutoTriggered: false)
    }

    @objc private func handleToggleHost() {
        guard let state else { return }
        if state.isHostRunning {
            Task { await state.stopHostService() }
        } else {
            // If an interactive confirmation sheet or permission guide is required,
            // surface the main window first so the sheet is visible to the user.
            state.refreshPermission()
            if !state.suppressAntiFraudWarning || !state.hasAllHostPermissions {
                MainPanelCoordinator.shared.showMainPanel(isAutoTriggered: false)
            }
            state.requestStartHost()
        }
    }

    @objc private func handleOpenSettings() {
        state?.selectedTab = .generalSettings
        MainPanelCoordinator.shared.showMainPanel(isAutoTriggered: false)
    }

    @objc private func handleQuit() {
        state?.prepareForImmediateExit()
        NSApp.terminate(nil)
    }

    // MARK: - Window Visibility Tracking

    private func installWindowObserversIfNeeded() {
        guard !didInstallWindowObservers else { return }
        didInstallWindowObservers = true
        let nc = NotificationCenter.default

        let immediateNames: [Notification.Name] = [
            NSWindow.didBecomeKeyNotification,
            NSWindow.didBecomeMainNotification,
            NSWindow.didMiniaturizeNotification,
            NSWindow.didDeminiaturizeNotification,
        ]
        for name in immediateNames {
            nc.addObserver(
                self,
                selector: #selector(handleImmediateWindowNotification(_:)),
                name: name,
                object: nil
            )
        }
        nc.addObserver(
            self,
            selector: #selector(handleWindowWillCloseNotification(_:)),
            name: NSWindow.willCloseNotification,
            object: nil
        )
    }

    @objc private func handleImmediateWindowNotification(_ note: Notification) {
        guard let win = note.object as? NSWindow,
              Self.isTrackedUserWindow(win) else { return }
        reconcileActivationPolicy()
    }

    @objc private func handleWindowWillCloseNotification(_ note: Notification) {
        guard let win = note.object as? NSWindow,
              Self.isTrackedUserWindow(win) else { return }
        // Reconcile excluding the closing window, and double-check on the next RunLoop turn
        // once AppKit finishes ordering the window out.
        reconcileActivationPolicy(excludingClosingWindow: win)
        DispatchQueue.main.async { [weak self] in
            self?.reconcileActivationPolicy()
        }
    }

    private static func isTrackedUserWindow(_ window: NSWindow) -> Bool {
        (window is RemoteProxyNSWindow) || (window.identifier == MainPanelCoordinator.mainPanelWindowIdentifier)
    }
}

private extension NSBezierPath {
    func fillWithOperation(_ op: NSCompositingOperation) {
        guard let ctx = NSGraphicsContext.current else { return }
        ctx.saveGraphicsState()
        ctx.compositingOperation = op
        NSColor.black.setFill()
        fill()
        ctx.restoreGraphicsState()
    }
}
