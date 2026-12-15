using System.Net;
using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace OpenUU.Shared;

internal sealed class TailNode
{
    public string? ID { get; init; }
    public string? HostName { get; init; }
    public string? DNSName { get; init; }
    public string[]? TailscaleIPs { get; init; }
    public string? CurAddr { get; init; }
    public string? PeerRelay { get; init; }
    public bool Active { get; init; }
    public bool Online { get; init; }

    [JsonIgnore]
    public string? IPv4 => TailscaleIPs?.FirstOrDefault(ip =>
        IPAddress.TryParse(ip, out var a) && a.ToString() == ip &&
        a.GetAddressBytes() is [100, >= 64 and <= 127, _, _]);
}

internal sealed record TailPeer(string Id, string Name, string Dns, string Ip, bool Online, bool Active, bool Direct)
{
    public override string ToString() => $"{(Online ? "●" : "○")} {Name}  ·  {Ip}";
}

// Status schema shared by the official CLI and the isolated helper.
// Never forward the auth URL, public endpoints or the complete network map to the core.
internal sealed class TailStatus
{
    public string? BackendState { get; init; }
    public string? AuthURL { get; init; }
    public TailNode? Self { get; init; }
    public Dictionary<string, TailNode?>? Peer { get; init; }

    [JsonIgnore]
    public Uri? Login => BackendState == "NeedsLogin" && Uri.TryCreate(AuthURL, UriKind.Absolute, out var url) &&
        url.Scheme == "https" && url.IdnHost == "login.tailscale.com" && url.UserInfo.Length == 0 &&
        url.IsDefaultPort ? url : null;

    [JsonIgnore]
    public string? Local => BackendState == "Running" ? Self?.IPv4 : null;

    public TailPeer[] Peers() => Local == null || Peer == null ? [] : Peer.Values
        .OfType<TailNode>().Where(p => !string.IsNullOrWhiteSpace(p.ID) && p.IPv4 != null)
        .Select(p => new TailPeer(p.ID!, p.HostName ?? p.IPv4!, p.DNSName ?? "", p.IPv4!, p.Online, p.Active,
            p.Active && !string.IsNullOrEmpty(p.CurAddr) && string.IsNullOrEmpty(p.PeerRelay)))
        .OrderByDescending(p => p.Online).ThenBy(p => p.Name).ThenBy(p => p.Id).ToArray();

    public static string Routes(bool only, bool plugin, string? token, string? local, TailPeer[] nodes,
        IReadOnlyDictionary<string, string> bindings) => JsonSerializer.Serialize(new {
        only, plugin, local, socket = plugin && local != null ? token : null,
        peers = nodes.Select(p => new { ip = p.Ip, name = p.Name, dns = p.Dns, active = p.Active,
            direct = p.Direct, device = bindings.GetValueOrDefault(p.Id, "") })
    });

    public static bool Verified(byte[] contents, string? expected) => expected?.Length == 64 &&
        Convert.ToHexString(SHA256.HashData(contents)).Equals(expected, StringComparison.OrdinalIgnoreCase);
}
