import Foundation
import CryptoKit
import Combine

struct TailStatus: Decodable, Sendable {
    struct Node: Decodable, Sendable {
        let ID, HostName, DNSName, CurAddr, PeerRelay: String?
        let TailscaleIPs: [String]?
        let Online, Active: Bool?

        var ipv4: String? {
            TailscaleIPs?.first { ip in
                let parts = ip.components(separatedBy: ".")
                let bytes = parts.compactMap(UInt8.init)
                return parts.count == 4 && bytes.count == 4 && bytes[0] == 100
                    && (64...127).contains(bytes[1]) && bytes.map(String.init) == parts
            }
        }
    }
    let BackendState: String
    let SelfNode: Node?
    let Peer: [String: Node]?
    let AuthURL: String?

    enum CodingKeys: String, CodingKey {
        case BackendState, Peer, AuthURL
        case SelfNode = "Self"
    }

    var login: URL? {
        guard BackendState == "NeedsLogin", let AuthURL, let url = URL(string: AuthURL),
              url.scheme == "https", url.host == "login.tailscale.com",
              url.user == nil, url.password == nil, url.port == nil else { return nil }
        return url
    }

    func peers(bindings: [String: String]) -> [TailPeer] {
        guard BackendState == "Running", let nodes = Peer else { return [] }
        return nodes.values.compactMap { node -> TailPeer? in
            guard let id = node.ID, !id.isEmpty, let ip = node.ipv4 else { return nil }
            return TailPeer(id: id, name: node.HostName ?? ip, dns: node.DNSName ?? "",
                            ip: ip, device: bindings[id] ?? "", online: node.Online == true,
                            active: node.Active == true, direct: node.Active == true &&
                                node.CurAddr?.isEmpty == false && (node.PeerRelay ?? "").isEmpty)
        }.sorted { ($0.online ? 0 : 1, $0.name, $0.id) < ($1.online ? 0 : 1, $1.name, $1.id) }
    }
}

struct TailPeer: Identifiable, Encodable, Sendable {
    let id, name, dns, ip, device: String
    let online, active, direct: Bool
}

struct TailManifest: Decodable, Sendable {
    let sha256, url: String
    var download: URL? {
        guard let u = URL(string: url), u.scheme == "https", u.host != nil else { return nil }
        return u
    }

    func verify(_ data: Data) throws {
        guard !data.isEmpty, data.count < 100_000_000,
              SHA256.hash(data: data).map({ String(format: "%02x", $0) }).joined() == sha256 else {
            throw CocoaError(.fileReadCorruptFile)
        }
    }

    func install(_ data: Data, at target: URL) throws {
        try verify(data)
        try FileManager.default.createDirectory(at: target.deletingLastPathComponent(),
                                               withIntermediateDirectories: true,
                                               attributes: [.posixPermissions: 0o700])
        try data.write(to: target, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: target.path)
    }
}

@MainActor
final class TailscaleProvider: ObservableObject {
    enum Mode: String { case off, system, plugin }
    struct Routes: Encodable {
        let only, plugin: Bool
        let local, socket: String?
        let peers: [TailPeer]
    }
    @Published private(set) var mode: Mode
    @Published private(set) var peers: [TailPeer] = []
    @Published private(set) var ip = ""
    @Published private(set) var state = "off"
    enum LoginStep: Equatable { case hidden, preparing, ready, timedOut, rejected }
    @Published private(set) var loginStep: LoginStep = .hidden
    @Published private(set) var openingLogin = false
    private(set) var login: URL?
    private let loginTimeout: Duration
    private var loginTimer: Task<Void, Never>?
    private var openLogin: ((URL) -> Bool)?
    @Published private(set) var installed: Bool
    @Published private(set) var busy = false
    @Published private(set) var issue: String?
    @Published var only: Bool {
        didSet { defaults.set(only, forKey: "ts.only"); publish() }
    }

    let manifest: TailManifest?
    let root: URL
    private let defaults: UserDefaults
    private var executable: URL { root.appendingPathComponent("openuu-tailscale") }
    private var bindings: [String: String] {
        get { defaults.dictionary(forKey: "ts.bindings") as? [String: String] ?? [:] }
        set { defaults.set(newValue, forKey: "ts.bindings") }
    }
    private let readSystem: @Sendable () -> TailStatus?
    private var endpoint = ""
    private var observer: Task<Void, Never>?
    private var generation = UUID()
    private var helper: Process?
    private var input: Pipe?
    private var socket: String?
    private var send: ((String) -> Void)?
    private var status: TailStatus?
    private var stopping = false

    init(root: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("OpenUU/Plugins/Tailscale"),
         manifestURL: URL? = Bundle.main.url(forResource: "tailscale", withExtension: "json"),
         defaults: UserDefaults = .standard,
         loginTimeout: Duration = .seconds(15),
         readSystem: @escaping @Sendable () -> TailStatus? = { TailscaleProvider.systemStatus() }) {
        self.loginTimeout = loginTimeout
        self.readSystem = readSystem
        self.root = root
        self.defaults = defaults
        manifest = manifestURL.flatMap { try? Data(contentsOf: $0) }.flatMap {
            try? JSONDecoder().decode(TailManifest.self, from: $0)
        }
        installed = FileManager.default.isExecutableFile(atPath: root.appendingPathComponent("openuu-tailscale").path)
        mode = Mode(rawValue: defaults.string(forKey: "ts.mode") ?? "") ?? .off
        only = defaults.bool(forKey: "ts.only")
    }

    nonisolated static var systemCLI: String? {
        ["/Applications/Tailscale.app/Contents/MacOS/Tailscale",
         "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    func start(endpoint: String, send: @escaping (String) -> Void) {
        self.endpoint = endpoint
        self.send = send
        select(mode)
    }

    func select(_ new: Mode) {
        guard !busy else { return }
        shutdown()
        issue = nil
        mode = new
        defaults.set(new.rawValue, forKey: "ts.mode")
        state = new == .off ? "off" : "starting"
        publish()
        let token = generation
        switch new {
        case .off: break
        case .system:
            let read = readSystem
            observer = Task { [weak self] in
                while !Task.isCancelled {
                    let result = await Task.detached(priority: .utility) { read() }.value
                    guard self?.generation == token else { return }
                    self?.update(result)
                    try? await Task.sleep(for: .seconds(6))
                }
            }
        case .plugin:
            do { try launch(token) } catch { state = "unavailable"; issue = "verify" }
        }
    }

    nonisolated static func systemStatus(cli: String? = systemCLI) -> TailStatus? {
        guard let cli else { return nil }
        let p = Process(), pipe = Pipe()
        p.executableURL = URL(fileURLWithPath: cli)
        p.arguments = ["status", "--json"]
        p.environment = ["HOME": NSHomeDirectory(), "PATH": "/usr/bin:/bin", "TAILSCALE_BE_CLI": "1"]
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        p.standardInput = FileHandle.nullDevice
        do { try p.run() } catch { return nil }
        DispatchQueue.global().asyncAfter(deadline: .now() + 4) {
            if p.isRunning { p.terminate() }
        }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return try? JSONDecoder().decode(TailStatus.self, from: data)
    }

    private func launch(_ token: UUID) throws {
        guard let manifest, endpoint.count == 64, endpoint.allSatisfy({ $0.isHexDigit }) else {
            throw CocoaError(.fileReadInvalidFileName)
        }
        try manifest.verify(Data(contentsOf: executable))
        let storage = root.appendingPathComponent("nodes/\(endpoint)")
        let runtime = URL(fileURLWithPath: "/tmp/openuu-\(token.uuidString)")
        let fm = FileManager.default
        try fm.createDirectory(at: storage, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try fm.createDirectory(at: runtime, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        let socket = runtime.appendingPathComponent("control").path
        let p = Process(), outgoing = Pipe(), incoming = Pipe()
        p.executableURL = executable
        p.arguments = [storage.path, socket, "ou-" + endpoint.prefix(32)]
        p.environment = ["HOME": NSHomeDirectory(), "PATH": "/usr/bin:/bin"]
        p.standardInput = outgoing
        p.standardOutput = incoming
        p.standardError = FileHandle.nullDevice
        p.terminationHandler = { [weak self] process in
            try? FileManager.default.removeItem(at: runtime)
            let success = process.terminationStatus == 0
            Task { @MainActor in
                guard let self, self.generation == token else { return }
                let logout = self.stopping
                self.shutdown()
                if logout {
                    self.busy = false
                    self.select(.off)
                    if !success { self.issue = "logoutFailed" }
                } else {
                    self.state = "unavailable"
                }
            }
        }
        do { try p.run() } catch { try? fm.removeItem(at: runtime); throw error }
        self.socket = socket
        helper = p
        input = outgoing
        observer = Task { [weak self] in
            do {
                for try await line in incoming.fileHandleForReading.bytes.lines {
                    guard self?.generation == token, !Task.isCancelled else { break }
                    self?.update(try JSONDecoder().decode(TailStatus.self, from: Data(line.utf8)))
                }
            } catch {
                if self?.generation == token { self?.update(nil) }
            }
        }
    }

    // tsnet starts signing in on launch. NeedsLogin can precede the URL by many snapshots.
    private func updateLogin(_ value: TailStatus?) {
        let needsLogin = mode == .plugin && value?.BackendState == "NeedsLogin"
        login = needsLogin ? value?.login : nil
        if needsLogin && (value?.AuthURL ?? "").isEmpty {
            guard loginStep != .preparing && loginStep != .timedOut else { return }
            loginStep = .preparing
            let timeout = loginTimeout
            loginTimer = Task { [weak self] in
                do { try await Task.sleep(for: timeout) } catch { return }
                guard let self, !Task.isCancelled else { return }
                self.cancelLoginOpen()
                self.loginStep = .timedOut
            }
            return
        }
        loginTimer?.cancel()
        loginTimer = nil
        let open = openLogin
        cancelLoginOpen()
        loginStep = !needsLogin ? .hidden : (login == nil ? .rejected : .ready)
        if let login, let open { openVerifiedLogin(login, open) }
    }

    func cancelLoginOpen() {
        openLogin = nil
        openingLogin = false
    }

    private func openVerifiedLogin(_ url: URL, _ open: (URL) -> Bool) {
        issue = open(url) ? nil : "browserFailed"
    }

    func signIn(open: @escaping (URL) -> Bool) {
        guard mode == .plugin, !busy, !openingLogin else { return }
        if let login {
            openVerifiedLogin(login, open)
        } else if loginStep == .preparing {
            openLogin = open
            openingLogin = true
        }
    }

    private func update(_ value: TailStatus?) {
        status = value
        if issue == "browserFailed", value?.login != login { issue = nil }
        updateLogin(value)
        ip = value?.BackendState == "Running" ? value?.SelfNode?.ipv4 ?? "" : ""
        switch value?.BackendState {
        case "Running": state = ip.isEmpty ? "unavailable" : "ready"
        case "NeedsLogin": state = "needsLogin"
        case "NeedsMachineAuth": state = "approval"
        case "Starting": state = "starting"
        default: state = "unavailable"
        }
        peers = ip.isEmpty ? [] : value?.peers(bindings: bindings) ?? []
        publish()
    }

    private func publish() {
        let routes = Routes(only: mode != .off && only, plugin: mode == .plugin,
                            local: ip.isEmpty ? nil : ip, socket: ip.isEmpty ? nil : socket, peers: peers)
        if let data = try? JSONEncoder().encode(routes) { send?(String(decoding: data, as: UTF8.self)) }
    }

    func remember(ip: String, device: String) {
        let match = peers.filter { $0.ip == ip }
        guard match.count == 1, !device.isEmpty else { return }
        bindings[match[0].id] = device
        update(status)
    }

    func forget(device: String) {
        bindings = bindings.filter { $0.value != device }
        if mode != .off { update(status) }
    }

    func shutdown() {
        generation = UUID()
        observer?.cancel()
        observer = nil
        try? input?.fileHandleForWriting.close()
        input = nil
        helper = nil
        socket = nil
        stopping = false
        update(nil)
    }

    func logout() {
        guard let input, !busy else { return }
        busy = true
        stopping = true
        do { try input.fileHandleForWriting.write(contentsOf: Data("logout\n".utf8)) }
        catch { busy = false; stopping = false; issue = "logoutFailed" }
    }

    func install(from url: URL) async {
        guard let manifest, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let data: Data
            if url.isFileURL { data = try Data(contentsOf: url) }
            else {
                guard url == manifest.download else { throw URLError(.badURL) }
                let (body, response) = try await URLSession.shared.data(from: url)
                guard (response as? HTTPURLResponse)?.statusCode == 200, response.url?.scheme == "https"
                    else { throw URLError(.badServerResponse) }
                data = body
            }
            try manifest.install(data, at: executable)
            installed = true
            issue = nil
        } catch { issue = "verify" }
    }

    func uninstall() {
        if mode == .plugin { select(.off) }
        do { try FileManager.default.removeItem(at: executable); installed = false; issue = nil }
        catch { issue = "removeFailed" }
    }
}
