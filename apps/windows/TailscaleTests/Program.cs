using System.Text.Json;
using OpenUU.Shared;

static void Check(bool value, string name)
{
    if (!value) throw new Exception(name);
    Console.WriteLine($"PASS {name}");
}

var status = JsonSerializer.Deserialize<TailStatus>("""
{
  "BackendState": "Running",
  "Self": {"TailscaleIPs":["fd7a:115c:a1e0::1","100.64.0.1"]},
  "Peer": {
    "a":{"ID":"nodeA","HostName":"PC","DNSName":"pc.example.","Online":true,"Active":true,"CurAddr":"public:123","TailscaleIPs":["100.127.0.2"]},
    "b":{"ID":"nodeB","Active":true,"PeerRelay":"other","CurAddr":"stale","TailscaleIPs":["100.65.0.3"]},
    "c":{"ID":"nodeC","Active":false,"CurAddr":"stale","TailscaleIPs":["100.64.0.5"]},
    "d":{"ID":"invalid","TailscaleIPs":["100.128.0.1","192.168.0.2","100.65.4","100.064.0.1"]},
    "e":{"TailscaleIPs":["100.65.0.1"]}
  }
}
""")!;
var peers = status.Peers();
Check(status.Local == "100.64.0.1" && peers.Length == 3, "only stable IDs and canonical tailnet IPv4");
Check(peers.Single(p => p.Direct).Id == "nodeA" && peers.Single(p => p.Id == "nodeB").Active, "active direct vs peer relay vs pending");
var routes = TailStatus.Routes(true, false, "wrong", status.Local, peers, new Dictionary<string,string>{{"nodeA","trusted"}});
Check(!routes.Contains("public:") && !routes.Contains("wrong") && routes.Contains("trusted"), "filtered route snapshot and trusted binding");
foreach (var url in new[]{"http://login.tailscale.com/a","https://login.tailscale.com.invalid/a","https://login.tailscale.com@invalid.test/","https://login.tailscale.com:222/a"})
    Check(new TailStatus {BackendState="NeedsLogin",AuthURL=url}.Login == null, "reject invalid login origin");
Check(new TailStatus {BackendState="NeedsLogin",AuthURL="https://login.tailscale.com/a/xyz"}.Login != null,"accept official login");
Check(new TailStatus {BackendState="Running",AuthURL="https://login.tailscale.com/a/xyz"}.Login == null,"ignore stale login");
var root = Directory.CreateTempSubdirectory("openuu-win-tests-").FullName;
try {
    // A missing endpoint deliberately prevents launching the fixture.
    using var provider = new TailscaleProvider(root, () => null, new(), () => {});
    provider.Select(TailMode.Plugin, true);
    Check(provider.State == "missing" && OpenUUNativeMethods.Only && !OpenUUNativeMethods.HasSocket, "no rollback to Iroh before login");
    var path = Path.Combine(root, "fixture");
    await File.WriteAllTextAsync(path,"test");
    await provider.InstallAsync(path);
    Check(provider.Installed && provider.Mode == TailMode.Plugin && OpenUUNativeMethods.Only, "verified install preserves strict mode");
    await File.WriteAllTextAsync(path,"corrupt");
    try { await provider.InstallAsync(path); throw new Exception("bad file accepted"); }
    catch (InvalidDataException) { }
    Check(File.ReadAllText(Path.Combine(root,"openuu-tailscale.exe")) == "test", "reject mismatched update without replacing installed file");
    provider.Uninstall();
    Check(!provider.Installed && !OpenUUNativeMethods.Only && provider.Mode == TailMode.Off, "uninstall clears routes");
}
finally { Directory.Delete(root, true); }

namespace OpenUU.Shared
{
    internal static class AppVersion { public static string Display => "test"; }
    internal static class OpenUUNativeMethods
    {
        public static bool Only, HasSocket;
        public static int openuu_set_tailscale_json(string json)
        {
            using var doc = JsonDocument.Parse(json);
            Only = doc.RootElement.GetProperty("only").GetBoolean();
            HasSocket = doc.RootElement.GetProperty("socket").ValueKind != JsonValueKind.Null;
            return 0;
        }
    }
}
