import AppKit
import Carbon
import Foundation

// Standalone regression test for Issue #52 (menu bar item, background Dock hiding,
// mutual-exclusion invariant, and silent login-item launch detection).
//
// Compile & run:
//   swiftc -parse-as-library apps/macos/Tests/MenuBarAndDockTests.swift \
//     -o /tmp/openuu-menubar-tests && /tmp/openuu-menubar-tests

// Pull in the pure value types under test via lightweight shim types needed by MenuBarAndDockCoordinator.swift
// or test them directly by compiling only the pure types extracted below? Better: compile against the real file!
// We provide minimal stubs for the app-level types referenced by `MenuBarAndDockCoordinator` so we test
// the EXACT production `BackgroundPresencePreferences`, `LaunchOriginDetector`, and `MenuBarHostVisualState` code!

extension Notification.Name {
    static let openuuLanguageDidChange = Notification.Name("openuu.languageDidChange")
}

enum SidebarTab {
    case generalSettings
}

enum L10n {
    static func t(_ key: String) -> String { key }
    static func f(_ key: String, _ args: CVarArg...) -> String { key }
}

final class OpenUULogger: @unchecked Sendable {
    static let shared = OpenUULogger()
    func info(_ tag: String, _ msg: String) {}
    func debug(_ tag: String, _ msg: String) {}
}

enum IconCompositor {
    @MainActor static let brandMarkIcon = NSImage(size: NSSize(width: 18, height: 18))
}

class RemoteProxyNSWindow: NSWindow {}

@MainActor
final class MainPanelCoordinator {
    static let shared = MainPanelCoordinator()
    static let mainPanelWindowIdentifier = NSUserInterfaceItemIdentifier("openuu.main.panel")
    func showMainPanel(isAutoTriggered: Bool = false) {}
}

@MainActor
final class AppState: ObservableObject {
    @Published var showMenuBarIcon: Bool = true
    @Published var hideDockInBackground: Bool = false
    @Published var isHostRunning: Bool = false
    @Published var hasActiveHostClient: Bool = false
    @Published var myFormattedDeviceCode: String = "123 456 789"
    @Published var myRawDeviceCode: String = "123456789"
    var suppressAntiFraudWarning: Bool = true
    var hasAllHostPermissions: Bool = true
    var selectedTab: SidebarTab = .generalSettings

    var backgroundPresencePrefs: BackgroundPresencePreferences {
        BackgroundPresencePreferences(
            showMenuBarIcon: showMenuBarIcon,
            hideDockInBackground: hideDockInBackground
        )
    }

    func copyMyDeviceCode() {}
    func stopHostService() async {}
    func refreshPermission() {}
    func requestStartHost() {}
    func prepareForImmediateExit() {}
    var windowVisibilityEvents: [Bool] = []
    var refreshSnapshotCount: Int = 0
    func handleUserWindowVisibilityChanged(hasOpenWindows: Bool) {
        windowVisibilityEvents.append(hasOpenWindows)
    }
    func refreshIdentitySnapshot(syncWanFields: Bool = false) {
        refreshSnapshotCount += 1
    }
}

@main
struct MenuBarAndDockTests {
    static func assertInvariant(_ prefs: BackgroundPresencePreferences, context: String) {
        precondition(
            prefs.showMenuBarIcon || !prefs.hideDockInBackground,
            "Invariant violated (\(context)): both menu bar and Dock would be hidden!"
        )
    }

    static func testMutualExclusionAndPersistence() {
        let suiteName = "ren.onekb.openuu.tests.menubar.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suiteName) else {
            preconditionFailure("Unable to create isolated UserDefaults suite")
        }
        defer {
            defaults.removePersistentDomain(forName: suiteName)
        }

        // 1. Default load: menu bar shown, Dock not hidden
        let initial = BackgroundPresencePreferences.load(from: defaults)
        precondition(initial.showMenuBarIcon == true)
        precondition(initial.hideDockInBackground == false)
        assertInvariant(initial, context: "initial load")

        // 2. Corrupted UserDefaults self-healing: (showMenuBar = false, hideDock = true) -> (true, true)
        defaults.set(false, forKey: BackgroundPresencePreferences.showMenuBarIconKey)
        defaults.set(true, forKey: BackgroundPresencePreferences.hideDockInBackgroundKey)
        let healed = BackgroundPresencePreferences.load(from: defaults)
        precondition(healed.showMenuBarIcon == true, "Expected corrupted state to heal showMenuBarIcon -> true")
        precondition(healed.hideDockInBackground == true)
        precondition(defaults.bool(forKey: BackgroundPresencePreferences.showMenuBarIconKey) == true)
        assertInvariant(healed, context: "self-healed load")

        // 3. Turning off menu bar while hideDock is ON must automatically turn OFF hideDock
        let afterMenuOff = healed.settingShowMenuBarIcon(false)
        precondition(afterMenuOff.showMenuBarIcon == false)
        precondition(afterMenuOff.hideDockInBackground == false)
        assertInvariant(afterMenuOff, context: "menu bar turned off")

        // 4. Turning on hideDock while menu bar is OFF must automatically turn ON menu bar
        let afterHideDockOn = afterMenuOff.settingHideDockInBackground(true)
        precondition(afterHideDockOn.showMenuBarIcon == true)
        precondition(afterHideDockOn.hideDockInBackground == true)
        assertInvariant(afterHideDockOn, context: "hide Dock turned on")

        // 5. Exhaustive transition check across all combinations
        let seeds = [
            BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: false),
            BackgroundPresencePreferences(showMenuBarIcon: false, hideDockInBackground: false),
            BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: true),
            BackgroundPresencePreferences(showMenuBarIcon: false, hideDockInBackground: true),
        ]
        for s in seeds {
            assertInvariant(s, context: "seed")
            assertInvariant(s.settingShowMenuBarIcon(true), context: "setMenu(true)")
            assertInvariant(s.settingShowMenuBarIcon(false), context: "setMenu(false)")
            assertInvariant(s.settingHideDockInBackground(true), context: "setHideDock(true)")
            assertInvariant(s.settingHideDockInBackground(false), context: "setHideDock(false)")
        }
    }

    static func testActivationPolicyResolution() {
        let standardPrefs = BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: false)
        precondition(standardPrefs.desiredActivationPolicy(hasOpenUserWindows: true) == .regular)
        precondition(standardPrefs.desiredActivationPolicy(hasOpenUserWindows: false) == .regular)

        let bgPrefs = BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: true)
        precondition(bgPrefs.desiredActivationPolicy(hasOpenUserWindows: true, menuBarAvailable: true) == .regular)
        precondition(bgPrefs.desiredActivationPolicy(hasOpenUserWindows: false, menuBarAvailable: true) == .accessory)
        // Fail-safe: if status item failed to install, never hide the Dock icon
        precondition(bgPrefs.desiredActivationPolicy(hasOpenUserWindows: false, menuBarAvailable: false) == .regular)
    }

    static func testLoginItemAndSilentLaunchDetection() {
        // Construct genuine AppleEvents matching macOS loginwindow (`kAELaunchedAsLogInItem`) vs normal Finder launch
        let loginEvent = NSAppleEventDescriptor(
            eventClass: AEEventClass(kCoreEventClass),
            eventID: AEEventID(kAEOpenApplication),
            targetDescriptor: nil,
            returnID: AEReturnID(kAutoGenerateReturnID),
            transactionID: AETransactionID(kAnyTransactionID)
        )
        loginEvent.setParam(
            NSAppleEventDescriptor(enumCode: LaunchOriginDetector.aeLaunchedAsLogInItem),
            forKeyword: AEKeyword(keyAEPropData)
        )
        precondition(LaunchOriginDetector.isLoginItemOpenAppleEvent(loginEvent) == true)

        let normalEvent = NSAppleEventDescriptor(
            eventClass: AEEventClass(kCoreEventClass),
            eventID: AEEventID(kAEOpenApplication),
            targetDescriptor: nil,
            returnID: AEReturnID(kAutoGenerateReturnID),
            transactionID: AETransactionID(kAnyTransactionID)
        )
        precondition(LaunchOriginDetector.isLoginItemOpenAppleEvent(normalEvent) == false)

        let bgPrefs = BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: true)
        let fgPrefs = BackgroundPresencePreferences(showMenuBarIcon: true, hideDockInBackground: false)

        // Silent launch requires BOTH hideDockInBackground AND a login/background launch signal
        precondition(
            LaunchOriginDetector.shouldStartSilentlyInBackground(
                prefs: bgPrefs,
                arguments: ["/Applications/OpenUU.app/Contents/MacOS/OpenUU"],
                isLoginItemAppleEvent: true
            ) == true
        )
        precondition(
            LaunchOriginDetector.shouldStartSilentlyInBackground(
                prefs: bgPrefs,
                arguments: ["/Applications/OpenUU.app/Contents/MacOS/OpenUU", "--launched-at-login"],
                isLoginItemAppleEvent: false
            ) == true
        )
        precondition(
            LaunchOriginDetector.shouldStartSilentlyInBackground(
                prefs: bgPrefs,
                arguments: ["/Applications/OpenUU.app/Contents/MacOS/OpenUU"],
                isLoginItemAppleEvent: false
            ) == false,
            "Interactive user launch must still open the main window even when hideDockInBackground is enabled"
        )
        precondition(
            LaunchOriginDetector.shouldStartSilentlyInBackground(
                prefs: fgPrefs,
                arguments: ["/Applications/OpenUU.app/Contents/MacOS/OpenUU", "--launched-at-login"],
                isLoginItemAppleEvent: true
            ) == false,
            "Login launch must open normally when hideDockInBackground is disabled"
        )
    }

    static func testMenuBarVisualStates() {
        precondition(MenuBarHostVisualState.resolve(isHostRunning: false, hasActiveHostClient: false) == .stopped)
        precondition(MenuBarHostVisualState.resolve(isHostRunning: false, hasActiveHostClient: true) == .stopped)
        precondition(MenuBarHostVisualState.resolve(isHostRunning: true, hasActiveHostClient: false) == .waiting)
        precondition(MenuBarHostVisualState.resolve(isHostRunning: true, hasActiveHostClient: true) == .connected)
    }

    static func main() {
        testMutualExclusionAndPersistence()
        testActivationPolicyResolution()
        testLoginItemAndSilentLaunchDetection()
        testMenuBarVisualStates()
        print("MenuBarAndDockTests: all assertions passed!")
    }
}
