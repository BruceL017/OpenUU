import Foundation

@main
struct TailscaleProviderTests {
    @MainActor
    static func main() async throws {
        let fm = FileManager.default
        let suite = "openuu-ts-test-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: suite)!
        let tmp = fm.temporaryDirectory.appendingPathComponent(suite)
        try fm.createDirectory(at: tmp, withIntermediateDirectories: false)
        defer {
            try? fm.removeItem(at: tmp)
            defaults.removePersistentDomain(forName: suite)
        }
        let fixture = #"""
        {"BackendState":"Running","Self":{"TailscaleIPs":["100.69.0.7"]},"Peer":{
          "one":{"ID":"n1","HostName":"studio","DNSName":"studio.example.ts.net.","TailscaleIPs":["fd7a::1","100.64.0.5"],"Online":true,"Active":true,"CurAddr":"10.0.0.1:4444"},
          "two":{"ID":"n2","HostName":"tablet","TailscaleIPs":["100.127.0.3"],"Online":true,"Active":true,"PeerRelay":"via another node","CurAddr":"10.0.0.2:4444"},
          "invalid":{"ID":"n3","HostName":"other","TailscaleIPs":["100.128.0.6","192.168.0.5"]}
        }}
        """#
        let cli = tmp.appendingPathComponent("tailscale")
        try Data("#!/bin/sh\n[ \"$*\" = 'status --json' ] || exit 3\ncat <<'EOF'\n\(fixture)\nEOF\n".utf8).write(to: cli)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: cli.path)
        precondition(TailscaleProvider.systemStatus(cli: nil) == nil)
        let status = TailscaleProvider.systemStatus(cli: cli.path)!
        let peers = status.peers(bindings: ["n1": "trusted"])
        precondition(peers.count == 2 && peers[0].direct && !peers[1].direct)
        precondition(peers[0].ip == "100.64.0.5" && peers[0].device == "trusted")
        for domain in ["login.tailscale.com", "login.tailscale.com.invalid", "evil.example"] {
            let body = #"{"BackendState":"NeedsLogin","AuthURL":"https://\#(domain)/a/example"}"#
            let value = try JSONDecoder().decode(TailStatus.self, from: Data(body.utf8))
            precondition((value.login != nil) == (domain == "login.tailscale.com"))
        }
        print("PASS system CLI fixture, path classification, missing client, login URL validation")
        let args = CommandLine.arguments
        let manager = TailscaleProvider(root: tmp.appendingPathComponent("plugin"),
                                         manifestURL: URL(fileURLWithPath: args[1]), defaults: defaults, readSystem: { status })
        var routes = ""
        manager.start(endpoint: String(repeating: "a", count: 64)) { routes = $0 }
        precondition(manager.mode == .off && !manager.installed)
        manager.select(.system)
        for _ in 0..<100 {
            if manager.state == "ready" { break }
            try await Task.sleep(for: .milliseconds(10))
        }
        precondition(manager.ip == "100.69.0.7" && manager.peers.count == 2)
        manager.remember(ip: "100.64.0.5", device: "trusted")
        precondition(routes.contains("trusted") && !routes.contains("10.0.0.1"))
        manager.forget(device: "trusted")
        precondition(!routes.contains("trusted"))
        manager.select(.off)
        precondition(manager.peers.isEmpty && manager.ip.isEmpty)
        print("PASS system selection, stable node binding, revocation and clearing")
        await manager.install(from: cli)
        precondition(!manager.installed && manager.issue == "verify")
        await manager.install(from: URL(fileURLWithPath: args[2]))
        precondition(manager.installed && manager.issue == nil)
        manager.only = true
        if args.contains("--login-url") {
            manager.select(.plugin)
            for _ in 0..<45 {
                if manager.login != nil || manager.issue != nil { break }
                try await Task.sleep(for: .seconds(1))
            }
            guard manager.login != nil else {
                print("Official URL not received, backend state", manager.state)
                manager.shutdown()
                throw URLError(.timedOut)
            }
            precondition(!routes.contains("https://"))
            print("PASS official login URL received, never opened or persisted")
            manager.select(.off)
            try await Task.sleep(for: .seconds(2))
        }
        let installed = manager.root.appendingPathComponent("openuu-tailscale")
        try Data("damaged".utf8).write(to: installed, options: .atomic)
        manager.select(.plugin)
        precondition(manager.state == "unavailable" && manager.issue == "verify")
        precondition(routes.contains("\"only\":true"))
        let node = manager.root.appendingPathComponent("nodes/test-state")
        try fm.createDirectory(at: node, withIntermediateDirectories: true)
        manager.uninstall()
        precondition(!manager.installed && manager.mode == .off && fm.fileExists(atPath: node.path))
        precondition(routes.contains("\"only\":false") && routes.contains("\"peers\":[]"))
        print("PASS install, tamper rejection, fail closed, disable, uninstall, retained state")
    }
}
