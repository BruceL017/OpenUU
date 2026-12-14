import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
@preconcurrency import ScreenCaptureKit

/// Tracks macOS application MRU activation order (`⌘Tab` order), enumerates all running apps & their windows
/// (including minimized, hidden, fullscreen, and other-Space windows), scans & caches installed applications,
/// and executes remote App Library lifecycle actions (`LAUNCH`, `NEW_WINDOW`, `CLOSE_WINDOW`, `QUIT`, `FORCE_QUIT`).
@MainActor
final class HostAppLibraryCatalog {
    private struct CachedInstalledApp {
        let bundleID: String
        let name: String
        let englishName: String
        let url: URL
        let iconB64: String
    }

    private var recentPIDs: [pid_t] = []
    private var installedCache: [CachedInstalledApp] = []
    private var lastInstalledScanAt: CFAbsoluteTime = 0
    private var iconCacheByBundleID: [String: String] = [:]
    private var compactIconCache: [String: String] = [:]
    private nonisolated(unsafe) var activationObserver: NSObjectProtocol?

    init() {
        if let front = NSWorkspace.shared.frontmostApplication {
            recentPIDs = [front.processIdentifier]
        }
        activationObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            let pid = app?.processIdentifier ?? 0
            guard pid > 0 else { return }
            Task { @MainActor [weak self] in
                self?.recordActivated(pid: pid)
            }
        }
    }

    deinit {
        if let obs = activationObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(obs)
        }
    }

    private func recordActivated(pid: pid_t) {
        recentPIDs.removeAll { $0 == pid }
        recentPIDs.insert(pid, at: 0)
        if recentPIDs.count > 128 {
            recentPIDs.removeLast(recentPIDs.count - 128)
        }
    }

    private func cachedIconB64(for bundleID: String, rawIcon: NSImage?) -> String {
        if let hit = iconCacheByBundleID[bundleID], !hit.isEmpty {
            return hit
        }
        let encoded = IconCompositor.encodeIconToBase64PNG(rawIcon, size: 128)
        if !encoded.isEmpty && !bundleID.isEmpty {
            iconCacheByBundleID[bundleID] = encoded
        }
        return encoded
    }

    private static func englishBundleName(for bundleURL: URL?, fallback: String) -> String {
        guard let url = bundleURL,
              let bundle = Bundle(url: url) else {
            return fallback
        }
        if let enPath = bundle.path(forResource: "InfoPlist", ofType: "strings", inDirectory: nil, forLocalization: "en"),
           let dict = NSDictionary(contentsOfFile: enPath) as? [String: Any],
           let enName = (dict["CFBundleDisplayName"] as? String) ?? (dict["CFBundleName"] as? String),
           !enName.isEmpty {
            return enName
        }
        if let rawInfo = NSDictionary(contentsOf: url.appendingPathComponent("Contents/Info.plist")) as? [String: Any],
           let rawName = (rawInfo["CFBundleDisplayName"] as? String) ?? (rawInfo["CFBundleName"] as? String),
           !rawName.isEmpty {
            return rawName
        }
        return url.deletingPathExtension().lastPathComponent
    }

    func buildAppList(
        includeInstalled: Bool,
        compactIcons: Bool = false,
        zoomCoordinator: MobileViewportCoordinator,
        virtualDisplayID: CGDirectDisplayID
    ) async -> [RemoteAppSummary] {
        let myPID = ProcessInfo.processInfo.processIdentifier
        let myBundleID = Bundle.main.bundleIdentifier ?? "ren.onekb.openuu"

        // Icons share the reliable control stream with session setup. Bound the
        // actual Base64 bytes per response without dropping any app or window.
        // Keep live Dock icons out of the bundle cache as their contents change.
        var remainingIconBytes = 32 * 1024
        @MainActor func listIcon(_ bid: String, live: String? = nil, fallback: @autoclosure () -> NSImage?) -> String {
            guard compactIcons else {
                if let live, !live.isEmpty { return live }
                return cachedIconB64(for: bid, rawIcon: fallback())
            }
            guard remainingIconBytes > 0 else { return "" }
            let icon: String
            if let live, let image = IconCompositor.decodeBase64PNG(live) {
                icon = IconCompositor.encodeIconToBase64PNG(image, size: 32)
            } else if let cached = compactIconCache[bid] {
                icon = cached
            } else {
                icon = IconCompositor.encodeIconToBase64PNG(fallback(), size: 32)
                if !icon.isEmpty && !bid.isEmpty { compactIconCache[bid] = icon }
            }
            guard icon.utf8.count <= remainingIconBytes else { return "" }
            remainingIconBytes -= icon.utf8.count
            return icon
        }

        // Reserve the first icon for the desktop entry even on a busy host.
        let desktopIcon = NSImage(systemSymbolName: "desktopcomputer", accessibilityDescription: L10n.t("device.full_desktop_a11y"))
        let desktopB64 = listIcon(MultiWindowCaptureManager.fullDesktopBundleID, fallback: desktopIcon)

        // 1. Gather front-to-back CG window Z-order + bounds across all Spaces
        let allCG = (CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
        let onScreenCG = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
        var zRankByWinID: [UInt32: Int] = [:]
        var onScreenIDs: Set<UInt32> = []
        for (idx, info) in onScreenCG.enumerated() {
            if let wid = (info[kCGWindowNumber as String] as? NSNumber)?.uint32Value, wid != 0 {
                if zRankByWinID[wid] == nil { zRankByWinID[wid] = idx }
                onScreenIDs.insert(wid)
            }
        }
        var cgTitleByWinID: [UInt32: String] = [:]
        var cgBoundsByWinID: [UInt32: CGRect] = [:]
        var cgWinsByPID: [pid_t: [UInt32]] = [:]
        for info in allCG {
            let layer = (info[kCGWindowLayer as String] as? NSNumber)?.intValue ?? -1
            guard layer == 0,
                  let wid = (info[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  wid != 0,
                  let pidNum = (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  pidNum > 0, pidNum != myPID,
                  let dict = info[kCGWindowBounds as String] as? NSDictionary,
                  let rect = CGRect(dictionaryRepresentation: dict),
                  rect.width >= 100, rect.height >= 80 else {
                continue
            }
            if let name = info[kCGWindowName as String] as? String, !name.isEmpty {
                cgTitleByWinID[wid] = name
            }
            cgBoundsByWinID[wid] = rect
            cgWinsByPID[pid_t(pidNum), default: []].append(wid)
        }

        let spaceSnap = CGSWindowSpaceInspector.currentSpaceSnapshot()
        let mainDisplayID = CGMainDisplayID()
        let mainBounds = CGDisplayBounds(mainDisplayID)
        let axTrusted = AXIsProcessTrusted()

        // 2. Enumerate ALL running regular Dock apps
        let runningRegular = NSWorkspace.shared.runningApplications.filter { app in
            guard app.processIdentifier > 0,
                  app.processIdentifier != myPID,
                  !app.isTerminated,
                  app.activationPolicy == .regular,
                  let bid = app.bundleIdentifier,
                  !bid.isEmpty,
                  bid != myBundleID else {
                return false
            }
            return true
        }

        var runningBundleIDs: Set<String> = []
        struct RunningCandidate {
            var summary: RemoteAppSummary
            var sortKey: (Int, Int, String)
        }
        var runningCandidates: [RunningCandidate] = []

        for app in runningRegular {
            guard let bid = app.bundleIdentifier else { continue }
            runningBundleIDs.insert(bid)
            let pid = app.processIdentifier
            let appName = app.localizedName ?? Self.englishBundleName(for: app.bundleURL, fallback: bid)
            let english = Self.englishBundleName(for: app.bundleURL, fallback: appName)

            var briefs: [RemoteAppWindowBrief] = []
            var seenWinIDs: Set<UInt32> = []

            if axTrusted {
                let appAX = AXUIElementCreateApplication(pid)
                AXUIElementSetMessagingTimeout(appAX, 0.45)
                for axWin in AXWindowLookup.allWindows(pid: pid) where AXWindowLookup.isStandardOrDialogWindow(axWin) {
                    guard let wid = AXWindowLookup.windowID(of: axWin), wid != 0, seenWinIDs.insert(wid).inserted else {
                        continue
                    }
                    let isMin = AXWindowLookup.isMinimized(axWin)
                    let isFS = AXWindowLookup.isFullScreen(axWin)
                    let rawTitle = (AXWindowLookup.title(of: axWin) ?? cgTitleByWinID[wid] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    let title = rawTitle.isEmpty ? appName : rawTitle
                    let frame = AXWindowLookup.frame(of: axWin) ?? cgBoundsByWinID[wid]
                    let locHint: String = {
                        if isMin { return "已最小化" }
                        if isFS { return "全屏" }
                        if let snap = spaceSnap {
                            let sps = CGSWindowSpaceInspector.spaceIDs(for: wid, connectionID: snap.connectionID)
                            if !sps.isEmpty && sps.isDisjoint(with: snap.activeSpaceIDs) {
                                return "其他桌面"
                            }
                        }
                        if let f = frame, virtualDisplayID != 0 {
                            let vb = CGDisplayBounds(virtualDisplayID)
                            if vb.width > 0 && vb.contains(CGPoint(x: f.midX, y: f.midY)) {
                                return "虚拟屏"
                            }
                        }
                        if let f = frame, !mainBounds.contains(CGPoint(x: f.midX, y: f.midY)) {
                            return "外接屏"
                        }
                        return ""
                    }()
                    briefs.append(
                        RemoteAppWindowBrief(
                            window_id: wid,
                            title: title,
                            is_minimized: isMin,
                            is_fullscreen: isFS,
                            location_hint: locHint
                        )
                    )
                }
            }

            // Fallback to ScreenCaptureKit / CGWindowList when AX is unavailable or missed a window (e.g. helper window)
            if briefs.isEmpty, let cgWins = cgWinsByPID[pid] {
                for wid in cgWins where onScreenIDs.contains(wid) && seenWinIDs.insert(wid).inserted {
                    let title = (cgTitleByWinID[wid] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    briefs.append(
                        RemoteAppWindowBrief(
                            window_id: wid,
                            title: title.isEmpty ? appName : title
                        )
                    )
                }
            }

            briefs.sort { a, b in
                let ra = zRankByWinID[a.window_id] ?? Int.max
                let rb = zRankByWinID[b.window_id] ?? Int.max
                if ra != rb { return ra < rb }
                return a.window_id < b.window_id
            }

            let mruIdx = recentPIDs.firstIndex(of: pid)
            let topZ = briefs.first.flatMap { zRankByWinID[$0.window_id] } ?? Int.max
            let sortTuple: (Int, Int, String)
            if let mruIdx {
                sortTuple = (0, mruIdx, appName)
            } else if topZ < Int.max {
                sortTuple = (1, topZ, appName)
            } else {
                sortTuple = (2, Int.max, appName)
            }

            let isZoomable = MobileZoomBook.isZoomable(bid)
            let zoomSteps = Int32(zoomCoordinator.currentZoomSteps(for: bid, deviceKind: zoomCoordinator.activeSpec?.deviceKind ?? "phone"))
            let iconB64 = listIcon(bid, fallback: app.icon)

            let summary = RemoteAppSummary(
                bundle_id: bid,
                name: appName,
                pid: UInt32(max(pid, 0)),
                window_count: UInt32(briefs.count),
                icon_png_b64: iconB64,
                is_installed_only: false,
                mru_rank: 0,
                windows: briefs,
                english_name: english,
                cannot_quit: bid == "com.apple.finder",
                zoom_steps: zoomSteps,
                is_zoomable: isZoomable
            )
            runningCandidates.append(RunningCandidate(summary: summary, sortKey: sortTuple))
        }

        // Also keep helper AppEx windows (such as WeChat Mini-Programs / Built-in Browser) if visible on screen
        if let scWindows = try? await WindowCatalog.fetchWindows() {
            var helperGroups: [String: [ShareableWindowItem]] = [:]
            for w in scWindows where !runningBundleIDs.contains(w.bundleID) && w.bundleID != myBundleID {
                helperGroups[w.bundleID, default: []].append(w)
            }
            let weChatApp = NSRunningApplication.runningApplications(withBundleIdentifier: WindowCatalog.weChatBundleID).first
            let helperRequests: [LiveDockIconExtractor.Request] = helperGroups.compactMap { (bid, items) in
                guard bid.localizedCaseInsensitiveContains("AppEx"),
                      let first = items.first,
                      let pid = first.window.owningApplication?.processID, pid != 0 else {
                    return nil
                }
                return LiveDockIconExtractor.Request(
                    windowID: first.windowID,
                    pid: pid,
                    rawBundleID: bid,
                    appName: first.appName,
                    windowTitle: first.title,
                    primaryAppName: weChatApp?.localizedName ?? "微信",
                    primaryBundleURLPath: weChatApp?.bundleURL?.path
                )
            }
            let liveIcons = await LiveDockIconExtractor.captureBatch(requests: helperRequests)
            for (bid, items) in helperGroups {
                guard let first = items.first else { continue }
                runningBundleIDs.insert(bid)
                let pid = first.window.owningApplication?.processID ?? 0
                let live = liveIcons[first.windowID]
                let iconB64 = listIcon(bid, live: live?.iconB64,
                                       fallback: NSRunningApplication(processIdentifier: pid)?.icon)
                let displayName: String = {
                    if let dt = live?.dockTitle, !dt.isEmpty { return dt }
                    if bid.localizedCaseInsensitiveContains("AppEx") && !first.title.isEmpty { return first.title }
                    return first.appName
                }()
                let briefs = items.map { RemoteAppWindowBrief(window_id: $0.windowID, title: $0.title) }
                let topZ = briefs.first.flatMap { zRankByWinID[$0.window_id] } ?? 9999
                let summary = RemoteAppSummary(
                    bundle_id: bid,
                    name: displayName,
                    pid: UInt32(max(pid, 0)),
                    window_count: UInt32(briefs.count),
                    icon_png_b64: iconB64,
                    is_installed_only: false,
                    mru_rank: 0,
                    windows: briefs,
                    english_name: first.appName,
                    cannot_quit: false,
                    zoom_steps: 0,
                    is_zoomable: false
                )
                runningCandidates.append(RunningCandidate(summary: summary, sortKey: (1, topZ, displayName)))
            }
        }

        runningCandidates.sort { lhs, rhs in
            if lhs.sortKey.0 != rhs.sortKey.0 { return lhs.sortKey.0 < rhs.sortKey.0 }
            if lhs.sortKey.1 != rhs.sortKey.1 { return lhs.sortKey.1 < rhs.sortKey.1 }
            return lhs.sortKey.2.localizedStandardCompare(rhs.sortKey.2) == .orderedAscending
        }

        var result: [RemoteAppSummary] = runningCandidates.enumerated().map { idx, cand in
            var s = cand.summary
            s.mru_rank = UInt32(idx + 1)
            return s
        }

        // 3. Optionally append installed (unopened) desktop apps
        if includeInstalled {
            refreshInstalledCacheIfNeeded(excludingBundleID: myBundleID)
            for item in installedCache where !runningBundleIDs.contains(item.bundleID) {
                let isZoomable = MobileZoomBook.isZoomable(item.bundleID)
                let zoomSteps = Int32(zoomCoordinator.currentZoomSteps(
                    for: item.bundleID,
                    deviceKind: zoomCoordinator.activeSpec?.deviceKind ?? "phone"
                ))
                result.append(
                    RemoteAppSummary(
                        bundle_id: item.bundleID,
                        name: item.name,
                        pid: 0,
                        window_count: 0,
                        icon_png_b64: item.iconB64,
                        is_installed_only: true,
                        mru_rank: 0,
                        windows: [],
                        english_name: item.englishName,
                        cannot_quit: item.bundleID == "com.apple.finder",
                        zoom_steps: zoomSteps,
                        is_zoomable: isZoomable
                    )
                )
            }
        }

        // 4. Insert Full Desktop entry at index 0
        let hostName = Host.current().localizedName ?? "Mac"
        let desktopEntry = RemoteAppSummary(
            bundle_id: MultiWindowCaptureManager.fullDesktopBundleID,
            name: L10n.f("device.full_desktop_name", hostName),
            pid: 0,
            window_count: 1,
            icon_png_b64: desktopB64,
            is_installed_only: false,
            mru_rank: 0,
            windows: [],
            english_name: "Full Desktop",
            cannot_quit: true,
            zoom_steps: 0,
            is_zoomable: false
        )
        result.insert(desktopEntry, at: 0)
        return result
    }

    private func refreshInstalledCacheIfNeeded(excludingBundleID: String) {
        let now = CFAbsoluteTimeGetCurrent()
        if !installedCache.isEmpty && (now - lastInstalledScanAt) < 45.0 {
            return
        }
        lastInstalledScanAt = now

        let fm = FileManager.default
        let roots: [URL] = [
            URL(fileURLWithPath: "/Applications", isDirectory: true),
            URL(fileURLWithPath: "/System/Applications", isDirectory: true),
            URL(fileURLWithPath: "/System/Applications/Utilities", isDirectory: true),
            URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Applications", isDirectory: true),
            URL(fileURLWithPath: "/System/Library/CoreServices/Finder.app", isDirectory: true)
        ]

        var appURLs: [URL] = []
        for root in roots {
            if root.pathExtension.lowercased() == "app" {
                if fm.fileExists(atPath: root.path) { appURLs.append(root) }
                continue
            }
            guard let items = try? fm.contentsOfDirectory(
                at: root,
                includingPropertiesForKeys: [.isDirectoryKey],
                options: [.skipsHiddenFiles, .skipsPackageDescendants]
            ) else { continue }
            for url in items {
                if url.pathExtension.lowercased() == "app" {
                    appURLs.append(url)
                } else if (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true,
                          let sub = try? fm.contentsOfDirectory(
                              at: url,
                              includingPropertiesForKeys: nil,
                              options: [.skipsHiddenFiles, .skipsPackageDescendants]
                          ) {
                    for s in sub where s.pathExtension.lowercased() == "app" {
                        appURLs.append(s)
                    }
                }
            }
        }

        var seenBundles: Set<String> = [excludingBundleID]
        var scanned: [CachedInstalledApp] = []
        for appURL in appURLs {
            guard let bundle = Bundle(url: appURL),
                  let bid = bundle.bundleIdentifier,
                  !bid.isEmpty,
                  seenBundles.insert(bid).inserted else {
                continue
            }
            let info = bundle.infoDictionary ?? [:]
            if let uiElem = info["LSUIElement"] {
                if (uiElem as? Bool) == true || (uiElem as? String) == "1" || (uiElem as? NSNumber)?.intValue == 1 {
                    continue
                }
            }
            if let bgOnly = info["LSBackgroundOnly"] {
                if (bgOnly as? Bool) == true || (bgOnly as? String) == "1" || (bgOnly as? NSNumber)?.intValue == 1 {
                    continue
                }
            }
            let localized = fm.displayName(atPath: appURL.path)
                .replacingOccurrences(of: ".app", with: "", options: [.caseInsensitive, .anchored, .backwards])
            let english = Self.englishBundleName(for: appURL, fallback: localized)
            let icon = NSWorkspace.shared.icon(forFile: appURL.path)
            let iconB64 = cachedIconB64(for: bid, rawIcon: icon)
            scanned.append(
                CachedInstalledApp(
                    bundleID: bid,
                    name: localized,
                    englishName: english,
                    url: appURL,
                    iconB64: iconB64
                )
            )
        }

        scanned.sort { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        installedCache = scanned
    }

    // MARK: - Remote App Lifecycle Actions

    func handleAppAction(
        action: Int32,
        bundleID: String,
        pid: UInt32,
        windowID: UInt32,
        captureManager: MultiWindowCaptureManager,
        zoomCoordinator: MobileViewportCoordinator
    ) async {
        switch action {
        case 0: // LAUNCH_OR_ACTIVATE
            await captureManager.focusAndShareSpecificWindow(bundleID: bundleID, windowID: windowID)
            if windowID != 0 {
                await zoomCoordinator.fitNewlyAdoptedWindowIfNeeded(windowID: windowID)
            }

        case 1: // NEW_WINDOW
            await openNewWindow(bundleID: bundleID, pid: pid_t(pid), captureManager: captureManager, zoomCoordinator: zoomCoordinator)

        case 2: // CLOSE_WINDOW
            guard windowID != 0 else { return }
            zoomCoordinator.restoreBeforeClosing(windowID: windowID)
            closeWindowSafely(windowID: CGWindowID(windowID), fallbackPID: pid_t(pid))
            try? await Task.sleep(for: .milliseconds(220))
            await captureManager.syncNow()

        case 3: // QUIT_APP
            await quitApplication(bundleID: bundleID, pid: pid_t(pid), force: false, captureManager: captureManager, zoomCoordinator: zoomCoordinator)

        case 4: // FORCE_QUIT_APP
            await quitApplication(bundleID: bundleID, pid: pid_t(pid), force: true, captureManager: captureManager, zoomCoordinator: zoomCoordinator)

        default:
            break
        }
    }

    private func openNewWindow(
        bundleID: String,
        pid: pid_t,
        captureManager: MultiWindowCaptureManager,
        zoomCoordinator: MobileViewportCoordinator
    ) async {
        let running = (pid > 0 ? NSRunningApplication(processIdentifier: pid) : nil)
            ?? NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).first
        guard let app = running else {
            await captureManager.addSharedApp(bundleID: bundleID)
            return
        }
        let targetPID = app.processIdentifier
        let beforeIDs = Set(AXWindowLookup.allWindows(pid: targetPID).compactMap { AXWindowLookup.windowID(of: $0) })

        if app.isHidden { app.unhide() }
        AXWindowLookup.activateProcess(targetPID)
        try? await Task.sleep(for: .milliseconds(60))

        var triggered = false
        if AXIsProcessTrusted() {
            triggered = AXWindowLookup.triggerNewWindowMenu(pid: targetPID)
        }
        if !triggered, let url = app.bundleURL {
            let cfg = NSWorkspace.OpenConfiguration()
            cfg.activates = true
            _ = try? await NSWorkspace.shared.openApplication(at: url, configuration: cfg)
        }

        var createdID: UInt32 = 0
        for _ in 0..<30 {
            try? await Task.sleep(for: .milliseconds(120))
            let current = AXWindowLookup.allWindows(pid: targetPID)
            if let newEl = current.first(where: {
                guard AXWindowLookup.isStandardOrDialogWindow($0),
                      let wid = AXWindowLookup.windowID(of: $0),
                      wid != 0 else { return false }
                return !beforeIDs.contains(wid)
            }), let wid = AXWindowLookup.windowID(of: newEl) {
                createdID = wid
                break
            }
        }

        await captureManager.focusAndShareSpecificWindow(bundleID: bundleID, windowID: createdID)
        if createdID != 0 {
            await zoomCoordinator.fitNewlyAdoptedWindowIfNeeded(windowID: createdID)
        }
    }

    private func closeWindowSafely(windowID: CGWindowID, fallbackPID: pid_t) {
        let info = (CGWindowListCopyWindowInfo([.optionIncludingWindow], windowID) as? [[String: Any]])?.first
        let resolvedPID = (info?[kCGWindowOwnerPID as String] as? NSNumber).map { pid_t($0.int32Value) } ?? fallbackPID
        guard resolvedPID > 0 else { return }
        let frame = (info?[kCGWindowBounds as String] as? NSDictionary).flatMap { CGRect(dictionaryRepresentation: $0) }
        guard let axWin = AXWindowLookup.find(pid: resolvedPID, windowID: windowID, frame: frame) else { return }
        if AXWindowLookup.isFullScreen(axWin) {
            _ = AXWindowLookup.setFullScreen(axWin, false)
            usleep(450_000)
        }
        _ = AXWindowLookup.pressCloseButton(of: axWin)
    }

    private func quitApplication(
        bundleID: String,
        pid: pid_t,
        force: Bool,
        captureManager: MultiWindowCaptureManager,
        zoomCoordinator: MobileViewportCoordinator
    ) async {
        guard bundleID != "com.apple.finder",
              bundleID != MultiWindowCaptureManager.fullDesktopBundleID else {
            return
        }
        let running = (pid > 0 ? NSRunningApplication(processIdentifier: pid) : nil)
            ?? NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).first
        guard let app = running else { return }

        if zoomCoordinator.activePlacedWindowID != 0 {
            zoomCoordinator.restoreBeforeClosing(windowID: zoomCoordinator.activePlacedWindowID)
        }
        if force {
            _ = app.forceTerminate()
        } else {
            _ = app.terminate()
        }
        for _ in 0..<16 {
            if app.isTerminated { break }
            try? await Task.sleep(for: .milliseconds(150))
        }
        await captureManager.syncNow()
    }
}
