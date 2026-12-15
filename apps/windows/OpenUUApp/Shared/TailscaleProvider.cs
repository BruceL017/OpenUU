using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;

namespace OpenUU.Shared;

public enum TailMode { Off, SystemClient, Plugin }

internal sealed class TailscaleProvider : IDisposable
{
    private const int MaxBytes = 64 * 1024 * 1024;
    private static readonly HttpClient Http = new() { MaxResponseContentBufferSize = MaxBytes, Timeout = TimeSpan.FromSeconds(50) };
    private static readonly string? Digest = typeof(TailscaleProvider).Assembly
        .GetCustomAttributes<AssemblyMetadataAttribute>().FirstOrDefault(a => a.Key == "TailscalePluginHash")?.Value;

    private readonly string _root;
    private readonly Func<string?> _endpoint;
    private readonly Dictionary<string, string> _bindings;
    private readonly Action _save;
    private readonly CancellationTokenSource _lifetime = new();
    private CancellationTokenSource? _poll;
    private Process? _helper;
    private string? _socket;
    private Uri? _login;
    private bool _openLogin;
    private bool _disposed;

    public TailMode Mode { get; private set; }
    public bool Only { get; private set; }
    public string State { get; private set; } = "off";
    public string? Local { get; private set; }
    public TailPeer[] Peers { get; private set; } = [];
    public bool Busy { get; private set; }
    public bool Installed => File.Exists(Executable);
    public bool Available => Digest?.Length == 64;
    private string Executable => Path.Combine(_root, "openuu-tailscale.exe");
    public event Action? Changed;

    public TailscaleProvider(string root, Func<string?> endpoint, Dictionary<string, string> bindings, Action save)
    {
        _root = root;
        _bindings = bindings;
        _endpoint = endpoint;
        _save = save;
    }

    // Publish the restriction synchronously, even while waiting for the CLI or login.
    private void Publish()
    {
        var json = TailStatus.Routes(Mode != TailMode.Off && Only, Mode == TailMode.Plugin, _socket, Local, Peers, _bindings);
        if (OpenUUNativeMethods.openuu_set_tailscale_json(json) != 0)
            throw new InvalidOperationException("Invalid Tailscale route snapshot");
        Changed?.Invoke();
    }

    public void Remember(string? ip, string? device)
    {
        if (string.IsNullOrEmpty(device) || ip == null) return;
        var matches = Peers.Where(p => p.Ip == ip).ToArray();
        if (matches.Length != 1 || _bindings.GetValueOrDefault(matches[0].Id) == device) return;
        _bindings[matches[0].Id] = device;
        _save();
        Publish();
    }

    public void Forget(string device)
    {
        foreach (var key in _bindings.Where(x => x.Value == device).Select(x => x.Key).ToArray())
            _bindings.Remove(key);
        _save();
        Publish();
    }

    public void SetOnly(bool value)
    {
        Only = value;
        Publish();
        _save();
    }

    public void Select(TailMode mode, bool only, bool persist = true)
    {
        if (_disposed) return;
        Stop();
        Mode = mode;
        Only = only;
        Update(null, mode == TailMode.Off ? "off" : "starting");
        if (persist) _save();
        if (mode == TailMode.Off) return;
        _poll = CancellationTokenSource.CreateLinkedTokenSource(_lifetime.Token);
        _ = ObserveAsync(mode, _poll.Token);
    }

    private void Update(TailStatus? status, string? state = null)
    {
        Local = status?.Local;
        Peers = status?.Peers() ?? [];
        _login = Mode == TailMode.Plugin ? status?.Login : null;
        State = state ?? status?.BackendState switch {
            "Running" when Local != null => "ready",
            "NeedsLogin" => "login",
            "NeedsMachineAuth" => "approval",
            "Starting" => "starting",
            _ => "unavailable"
        };
        Publish();
        if (_openLogin && _login != null) Login();
        if (State != "login") _openLogin = false;
    }

    private static ProcessStartInfo Command(string path, params string[] arguments)
    {
        var start = new ProcessStartInfo(path) {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true,
            RedirectStandardOutput = true, StandardOutputEncoding = System.Text.Encoding.UTF8
        };
        foreach (var arg in arguments) start.ArgumentList.Add(arg);
        return start;
    }

    private static void Terminate(Process? process)
    {
        if (process == null) return;
        try { if (!process.HasExited) process.Kill(); } catch (InvalidOperationException) { }
        catch (System.ComponentModel.Win32Exception) { }
        process.Dispose();
    }

    private static async Task<TailStatus?> ReadSystemAsync(string path, CancellationToken token)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        timeout.CancelAfter(TimeSpan.FromSeconds(5));
        var cli = Process.Start(Command(path, "status", "--json"));
        if (cli == null) return null;
        try {
            var json = await cli.StandardOutput.ReadToEndAsync(timeout.Token);
            await cli.WaitForExitAsync(timeout.Token);
            return cli.ExitCode == 0 ? JsonSerializer.Deserialize<TailStatus>(json) : null;
        }
        finally { Terminate(cli); }
    }

    private async Task ObserveAsync(TailMode mode, CancellationToken token)
    {
        if (mode == TailMode.SystemClient) {
            var path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Tailscale", "tailscale.exe");
            while (!token.IsCancellationRequested) {
                TailStatus? status = null;
                try { if (File.Exists(path)) status = await ReadSystemAsync(path, token); }
                catch (Exception e) when (e is IOException or JsonException or OperationCanceledException or System.ComponentModel.Win32Exception) { }
                if (token.IsCancellationRequested) return;
                Update(status, File.Exists(path) ? null : "no_cli");
                try { await Task.Delay(4000, token); } catch (OperationCanceledException) { return; }
            }
            return;
        }
        if (!Available || !Installed) { Update(null, Available ? "missing" : "no_build"); return; }
        try {
            var endpoint = _endpoint();
            if (endpoint?.Length != 64 || !endpoint.All(Uri.IsHexDigit)) { Update(null, "unavailable"); return; }
            var state = Path.Combine(_root, "nodes", endpoint);
            Directory.CreateDirectory(state);
            // Keep the checked file open without write/delete sharing through process creation.
            using (var file = File.Open(Executable, FileMode.Open, FileAccess.Read, FileShare.Read)) {
                var hash = await SHA256.HashDataAsync(file, token);
                if (token.IsCancellationRequested) return;
                if (!Convert.ToHexString(hash).Equals(Digest, StringComparison.OrdinalIgnoreCase)) {
                    Update(null, "verify"); return;
                }
                _socket = Convert.ToHexString(RandomNumberGenerator.GetBytes(32)).ToLowerInvariant();
                _helper = Process.Start(Command(Executable, state, _socket, "ou-" + endpoint[..32]))
                    ?? throw new IOException();
            }
            var reader = _helper.StandardOutput;
            while (!token.IsCancellationRequested) {
                using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
                timeout.CancelAfter(TimeSpan.FromSeconds(30));
                var line = await reader.ReadLineAsync(timeout.Token);
                if (token.IsCancellationRequested || line == null) break;
                Update(JsonSerializer.Deserialize<TailStatus>(line));
            }
        }
        catch (Exception e) when (e is IOException or OperationCanceledException or JsonException or
            UnauthorizedAccessException or System.ComponentModel.Win32Exception or ObjectDisposedException) { }
        finally {
            if (!token.IsCancellationRequested) {
                Stop();
                Update(null, "unavailable");
            }
        }
    }

    public void Login()
    {
        if (_login == null) { _openLogin = true; return; }
        _openLogin = false;
        try { Process.Start(new ProcessStartInfo(_login.AbsoluteUri) { UseShellExecute = true }); }
        catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception) {
            State = "browser"; Changed?.Invoke();
        }
    }

    private void Stop()
    {
        _poll?.Cancel();
        _poll?.Dispose();
        _poll = null;
        _socket = null;
        _openLogin = false;
        _login = null;
        var process = _helper;
        _helper = null;
        if (process != null) {
            try { process.StandardInput.Close(); } catch (IOException) { }
            try { process.WaitForExit(300); } catch (InvalidOperationException) { }
            Terminate(process);
        }
    }

    public async Task LogoutAsync()
    {
        if (_helper == null || Busy) return;
        Busy = true;
        var process = _helper;
        _helper = null;
        Stop();
        Update(null, "starting");
        try {
            await process.StandardInput.WriteLineAsync("logout");
            await process.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(12));
            if (process.ExitCode != 0) throw new IOException();
            Select(TailMode.Off, false);
        }
        finally { Terminate(process); Busy = false; Changed?.Invoke(); }
    }

    private async Task<byte[]> DownloadAsync()
    {
        var tag = AppVersion.Display;
        var asset = $"OpenUU-{tag}-Tailscale-win-x64.exe";
        foreach (var prefix in new[] { "https://openuu.1kb.ren/v1/r2/", "https://openuu.1kb.ren/v1/download/",
                     "https://github.com/onekb/OpenUU/releases/download/" }) {
            try {
                var bytes = await Http.GetByteArrayAsync($"{prefix}{tag}/{asset}", _lifetime.Token);
                if (TailStatus.Verified(bytes, Digest)) return bytes;
            }
            catch (Exception e) when (e is HttpRequestException or TaskCanceledException) { }
            _lifetime.Token.ThrowIfCancellationRequested();
        }
        throw new IOException();
    }

    public async Task InstallAsync(string? source)
    {
        if (Busy || !Available) return;
        Busy = true;
        Changed?.Invoke();
        try {
            if (source != null && new FileInfo(source).Length > MaxBytes) throw new InvalidDataException();
            var bytes = source == null ? await DownloadAsync() : await File.ReadAllBytesAsync(source, _lifetime.Token);
            if (!TailStatus.Verified(bytes, Digest)) throw new InvalidDataException();
            Directory.CreateDirectory(_root);
            var tmp = Executable + "." + Guid.NewGuid().ToString("N");
            try {
                await File.WriteAllBytesAsync(tmp, bytes, _lifetime.Token);
                if (_disposed) return;
                bool replacing = Mode == TailMode.Plugin;
                if (replacing) Stop();
                try { File.Move(tmp, Executable, true); }
                catch {
                    if (replacing) Select(TailMode.Plugin, Only);
                    throw;
                }
                Select(TailMode.Plugin, Only);
            }
            finally { File.Delete(tmp); }
        }
        finally { Busy = false; Changed?.Invoke(); }
    }

    public void Uninstall()
    {
        if (Mode == TailMode.Plugin) Select(TailMode.Off, false);
        File.Delete(Executable);
        Changed?.Invoke();
    }

    public void Dispose()
    {
        _disposed = true;
        _lifetime.Cancel();
        Stop();
        _lifetime.Dispose();
    }
}
