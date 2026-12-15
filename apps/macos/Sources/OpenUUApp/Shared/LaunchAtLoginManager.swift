import Foundation
import ServiceManagement

/// Manages macOS Launch at Login via Apple's native `SMAppService.mainApp` (macOS 13+),
/// with automatic fallback to a user LaunchAgent plist when running an ad-hoc / unbundled build.
enum LaunchAtLoginManager {
    enum Status {
        case enabled
        case requiresApproval
        case disabled
    }

    private static let fallbackAgentLabel = "ren.onekb.openuu.autostart"

    private static var fallbackPlistURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library", isDirectory: true)
            .appendingPathComponent("LaunchAgents", isDirectory: true)
            .appendingPathComponent("\(fallbackAgentLabel).plist")
    }

    static func currentStatus() -> Status {
        if Bundle.main.bundleURL.pathExtension == "app" {
            switch SMAppService.mainApp.status {
            case .enabled:
                return .enabled
            case .requiresApproval:
                return .requiresApproval
            default:
                break
            }
        }
        if FileManager.default.fileExists(atPath: fallbackPlistURL.path) {
            return .enabled
        }
        return .disabled
    }

    static func setEnabled(_ enabled: Bool) -> Result<Status, Error> {
        if enabled {
            // Remove any stale fallback plist first to avoid duplicate launches.
            try? FileManager.default.removeItem(at: fallbackPlistURL)

            if Bundle.main.bundleURL.pathExtension == "app" {
                do {
                    try SMAppService.mainApp.register()
                    let st = currentStatus()
                    if st == .enabled || st == .requiresApproval {
                        OpenUULogger.shared.info("STARTUP", "Registered SMAppService.mainApp login item (status=\(st))")
                        return .success(st)
                    }
                } catch {
                    OpenUULogger.shared.warn("STARTUP", "SMAppService.mainApp.register() failed (\(error.localizedDescription)); falling back to LaunchAgent")
                }
            }

            do {
                try writeFallbackLaunchAgent()
                OpenUULogger.shared.info("STARTUP", "Installed fallback LaunchAgent at \(fallbackPlistURL.path)")
                return .success(.enabled)
            } catch {
                OpenUULogger.shared.error("STARTUP", "Failed to write fallback LaunchAgent: \(error.localizedDescription)")
                return .failure(error)
            }
        } else {
            var lastError: Error?
            if Bundle.main.bundleURL.pathExtension == "app" {
                let st = SMAppService.mainApp.status
                if st == .enabled || st == .requiresApproval {
                    do {
                        try SMAppService.mainApp.unregister()
                        OpenUULogger.shared.info("STARTUP", "Unregistered SMAppService.mainApp login item")
                    } catch {
                        lastError = error
                        OpenUULogger.shared.warn("STARTUP", "SMAppService.mainApp.unregister() error: \(error.localizedDescription)")
                    }
                }
            }

            if FileManager.default.fileExists(atPath: fallbackPlistURL.path) {
                do {
                    try FileManager.default.removeItem(at: fallbackPlistURL)
                    OpenUULogger.shared.info("STARTUP", "Removed fallback LaunchAgent")
                } catch {
                    lastError = lastError ?? error
                }
            }

            let finalStatus = currentStatus()
            if finalStatus == .disabled {
                return .success(.disabled)
            }
            if let err = lastError {
                return .failure(err)
            }
            return .success(finalStatus)
        }
    }

    static func openSystemLoginItemsSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }

    private static func writeFallbackLaunchAgent() throws {
        let dir = fallbackPlistURL.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        let programArgs: [String]
        if Bundle.main.bundleURL.pathExtension == "app" {
            programArgs = ["/usr/bin/open", "-a", Bundle.main.bundleURL.path, "--args", LaunchOriginDetector.launchedAtLoginFlag]
        } else if let execPath = Bundle.main.executablePath {
            programArgs = [execPath, LaunchOriginDetector.launchedAtLoginFlag]
        } else {
            throw NSError(
                domain: "OpenUU.LaunchAtLogin",
                code: -1,
                userInfo: [NSLocalizedDescriptionKey: "Unable to resolve OpenUU executable path"]
            )
        }

        let plist: [String: Any] = [
            "Label": fallbackAgentLabel,
            "ProgramArguments": programArgs,
            "RunAtLoad": true,
            "KeepAlive": false,
            "LimitLoadToSessionType": "Aqua"
        ]
        let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try data.write(to: fallbackPlistURL, options: .atomic)
    }
}
