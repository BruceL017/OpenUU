import AppKit
import Combine
import Foundation
import SwiftUI

// MARK: - Server-Controlled Community & Announcement Models

struct CommunityFeedResponse: Codable, Equatable, Sendable {
    let schemaVersion: Int
    let source: String?
    let requestedLang: String
    let resolvedLang: String
    let refreshIntervalSec: Int
    let updatedAt: String
    let groupChat: GroupChatConfig
    let announcements: AnnouncementsConfig

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case source
        case requestedLang = "requested_lang"
        case resolvedLang = "resolved_lang"
        case refreshIntervalSec = "refresh_interval_sec"
        case updatedAt = "updated_at"
        case groupChat = "group_chat"
        case announcements
    }
}

struct GroupChatConfig: Codable, Equatable, Sendable {
    let enabled: Bool
    let entryTitle: String
    let entrySubtitle: String
    let entryImageUrl: String?
    let modalTitle: String
    let modalSubtitle: String
    let tabs: [GroupChatTab]

    enum CodingKeys: String, CodingKey {
        case enabled
        case entryTitle = "entry_title"
        case entrySubtitle = "entry_subtitle"
        case entryImageUrl = "entry_image_url"
        case modalTitle = "modal_title"
        case modalSubtitle = "modal_subtitle"
        case tabs
    }
}

struct GroupChatTab: Codable, Equatable, Identifiable, Sendable {
    let id: String
    let label: String
    let title: String
    let description: String
    let imageUrl: String?
    let copyLabel: String?
    let copyValue: String?
    let actionLabel: String?
    let actionUrl: String?

    enum CodingKeys: String, CodingKey {
        case id
        case label
        case title
        case description
        case imageUrl = "image_url"
        case copyLabel = "copy_label"
        case copyValue = "copy_value"
        case actionLabel = "action_label"
        case actionUrl = "action_url"
    }
}

struct AnnouncementsConfig: Codable, Equatable, Sendable {
    let enabled: Bool
    let entryTitle: String
    let entryImageUrl: String?
    let items: [AnnouncementItem]

    enum CodingKeys: String, CodingKey {
        case enabled
        case entryTitle = "entry_title"
        case entryImageUrl = "entry_image_url"
        case items
    }
}

struct AnnouncementItem: Codable, Equatable, Identifiable, Sendable {
    let id: String
    let title: String
    let summary: String
    let body: String
    let imageUrl: String?
    let linkLabel: String?
    let linkUrl: String?
    let publishedAt: String
    let pinned: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case title
        case summary
        case body
        case imageUrl = "image_url"
        case linkLabel = "link_label"
        case linkUrl = "link_url"
        case publishedAt = "published_at"
        case pinned
    }
}

// MARK: - Community Feed Manager (Relative 30-Minute Per-Launch Refresh)

@MainActor
final class CommunityFeedManager: ObservableObject {
    static let defaultRefreshIntervalSec: TimeInterval = 30 * 60 // 30 minutes
    private static let maxPersistedReadIDs = 200

    private enum PrefKey {
        static let readAnnouncementIDs = "openuu.community.readAnnouncementIDs"
        static let cachedFeedPrefix = "openuu.community.cachedFeed."
    }

    @Published var feed: CommunityFeedResponse?
    @Published var isLoading: Bool = false
    @Published var lastError: String?
    @Published var lastRefreshedAt: Date?
    @Published var showingGroupChatSheet: Bool = false
    @Published var showingAnnouncementsSheet: Bool = false
    @Published private(set) var readAnnouncementIDs: Set<String>

    var coordURLProvider: (() -> String)?

    nonisolated(unsafe) private var refreshLoopTask: Task<Void, Never>?
    nonisolated(unsafe) private var langObserver: NSObjectProtocol?
    nonisolated(unsafe) private var wakeObserver: NSObjectProtocol?
    private var lastFetchMonotonic: Date?
    private var activeLangCode: String = L10n.current.rawValue

    init() {
        let savedIDs = UserDefaults.standard.stringArray(forKey: PrefKey.readAnnouncementIDs) ?? []
        self.readAnnouncementIDs = Set(savedIDs)
        self.feed = Self.loadCachedFeed(for: L10n.current.rawValue)

        langObserver = NotificationCenter.default.addObserver(
            forName: .openuuLanguageDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let newLang = L10n.current.rawValue
                if newLang != self.activeLangCode {
                    self.activeLangCode = newLang
                    if let cached = Self.loadCachedFeed(for: newLang) {
                        self.feed = cached
                    }
                    await self.refresh(force: false)
                }
            }
        }

        wakeObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, MenuBarAndDockCoordinator.hasOpenUserWindows() else { return }
                await self.refreshIfStale()
            }
        }
    }

    deinit {
        refreshLoopTask?.cancel()
        if let langObserver {
            NotificationCenter.default.removeObserver(langObserver)
        }
        if let wakeObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(wakeObserver)
        }
    }

    var effectiveRefreshIntervalSec: TimeInterval {
        let serverSec = TimeInterval(feed?.refreshIntervalSec ?? Int(Self.defaultRefreshIntervalSec))
        return max(300, serverSec)
    }

    var groupChatConfig: GroupChatConfig? {
        guard let cfg = feed?.groupChat, cfg.enabled, !cfg.tabs.isEmpty else { return nil }
        return cfg
    }

    var announcements: [AnnouncementItem] {
        guard let cfg = feed?.announcements, cfg.enabled else { return [] }
        return cfg.items
    }

    var latestAnnouncement: AnnouncementItem? {
        announcements.first
    }

    var unreadAnnouncementCount: Int {
        announcements.reduce(0) { count, item in
            count + (readAnnouncementIDs.contains(item.id) ? 0 : 1)
        }
    }

    var hasUnreadAnnouncement: Bool {
        unreadAnnouncementCount > 0
    }

    func isUnread(_ item: AnnouncementItem) -> Bool {
        !readAnnouncementIDs.contains(item.id)
    }

    func markAsRead(_ id: String) {
        guard !id.isEmpty, !readAnnouncementIDs.contains(id) else { return }
        readAnnouncementIDs.insert(id)
        persistReadIDs()
    }

    func markAllAsRead() {
        var changed = false
        for item in announcements {
            if readAnnouncementIDs.insert(item.id).inserted {
                changed = true
            }
        }
        if changed {
            persistReadIDs()
        }
    }

    func refreshIfStale() async {
        if let last = lastFetchMonotonic {
            guard Date().timeIntervalSince(last) >= effectiveRefreshIntervalSec else { return }
        }
        await refresh(force: false)
    }

    /// Starts the per-launch relative 30-minute refresh countdown.
    /// Each client counts down from its own launch time (with a small random startup delay),
    /// ensuring global clients do not refresh at the same wall-clock second.
    func startScheduledRefresh() {
        refreshLoopTask?.cancel()
        refreshLoopTask = Task { @MainActor [weak self] in
            // Spread initial fetch slightly (1.5s–4.5s) after launch so UI renders immediately
            let startupDelayMs = Int.random(in: 1500...4500)
            try? await Task.sleep(for: .milliseconds(startupDelayMs))
            guard !Task.isCancelled, let self else { return }

            if MenuBarAndDockCoordinator.hasOpenUserWindows() {
                await self.refresh(force: false)
            }

            while !Task.isCancelled {
                let waitSec = self.effectiveRefreshIntervalSec
                try? await Task.sleep(for: .seconds(waitSec))
                guard !Task.isCancelled else { break }
                if MenuBarAndDockCoordinator.hasOpenUserWindows() {
                    await self.refresh(force: false)
                }
            }
        }
    }

    func refresh(force: Bool = false) async {
        guard !isLoading else { return }
        let lang = L10n.current.rawValue
        activeLangCode = lang

        let envOverride = ProcessInfo.processInfo.environment["OPENUU_COMMUNITY_URL"]?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let coordBase = (coordURLProvider?() ?? "https://openuu.1kb.ren")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let baseURL = (envOverride?.isEmpty == false ? envOverride! : (coordBase.isEmpty ? "https://openuu.1kb.ren" : coordBase))

        var comps = URLComponents(string: "\(baseURL)/v1/community")
        var queryItems = [URLQueryItem(name: "lang", value: lang)]
        if force {
            queryItems.append(URLQueryItem(name: "refresh", value: "1"))
        }
        comps?.queryItems = queryItems

        guard let url = comps?.url else { return }

        isLoading = true
        lastError = nil
        defer { isLoading = false }

        var req = URLRequest(url: url, cachePolicy: force ? .reloadIgnoringLocalCacheData : .useProtocolCachePolicy, timeoutInterval: 12)
        req.setValue("application/json", forHTTPHeaderField: "Accept")

        do {
            let (data, resp) = try await URLSession.shared.data(for: req)
            guard let http = resp as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
                let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
                lastError = "HTTP \(code)"
                OpenUULogger.shared.warn("COMMUNITY", "feed fetch failed status=\(code) url=\(url.absoluteString)")
                return
            }
            let decoded = try JSONDecoder().decode(CommunityFeedResponse.self, from: data)
            self.feed = decoded
            self.lastRefreshedAt = Date()
            self.lastFetchMonotonic = Date()
            Self.saveCachedFeed(data, for: lang)
            OpenUULogger.shared.debug(
                "COMMUNITY",
                "feed refreshed lang=\(decoded.resolvedLang) tabs=\(decoded.groupChat.tabs.count) announcements=\(decoded.announcements.items.count)"
            )
        } catch {
            lastError = error.localizedDescription
            OpenUULogger.shared.warn("COMMUNITY", "feed fetch error: \(error.localizedDescription)")
        }
    }

    private func persistReadIDs() {
        let trimmed = Array(readAnnouncementIDs.prefix(Self.maxPersistedReadIDs))
        UserDefaults.standard.set(trimmed, forKey: PrefKey.readAnnouncementIDs)
    }

    private static func loadCachedFeed(for lang: String) -> CommunityFeedResponse? {
        guard let data = UserDefaults.standard.data(forKey: PrefKey.cachedFeedPrefix + lang) else {
            return nil
        }
        return try? JSONDecoder().decode(CommunityFeedResponse.self, from: data)
    }

    private static func saveCachedFeed(_ data: Data, for lang: String) {
        UserDefaults.standard.set(data, forKey: PrefKey.cachedFeedPrefix + lang)
    }
}

// MARK: - Lightweight Cached Remote Image Loader (R2 Assets)

@MainActor
final class RemoteImageLoader: ObservableObject {
    @Published var image: NSImage?
    @Published var isLoading: Bool = false
    @Published var didFail: Bool = false

    private static let cache = NSCache<NSString, NSImage>()
    private var loadTask: Task<Void, Never>?

    func load(urlString: String?, forceReload: Bool = false) {
        loadTask?.cancel()
        image = nil
        didFail = false

        guard let raw = urlString?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty,
              let url = URL(string: raw) else {
            isLoading = false
            return
        }

        let cacheKey = raw as NSString
        if !forceReload, let cached = Self.cache.object(forKey: cacheKey) {
            self.image = cached
            self.isLoading = false
            return
        }

        isLoading = true
        loadTask = Task { [weak self] in
            var req = URLRequest(
                url: url,
                cachePolicy: forceReload ? .reloadIgnoringLocalCacheData : .returnCacheDataElseLoad,
                timeoutInterval: 15
            )
            req.setValue("image/*", forHTTPHeaderField: "Accept")
            do {
                let (data, resp) = try await URLSession.shared.data(for: req)
                guard !Task.isCancelled else { return }
                guard let http = resp as? HTTPURLResponse,
                      (200...299).contains(http.statusCode),
                      let nsImg = NSImage(data: data) else {
                    await MainActor.run {
                        self?.isLoading = false
                        self?.didFail = true
                    }
                    return
                }
                Self.cache.setObject(nsImg, forKey: cacheKey)
                await MainActor.run {
                    self?.image = nsImg
                    self?.isLoading = false
                    self?.didFail = false
                }
            } catch {
                guard !Task.isCancelled else { return }
                await MainActor.run {
                    self?.isLoading = false
                    self?.didFail = true
                }
            }
        }
    }

    deinit {
        loadTask?.cancel()
    }
}
