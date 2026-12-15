using System.IO;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace OpenUU.Service;

using OpenUU.Shared;

public static class OpenUUServiceConstants
{
    public const string ServiceName = "OpenUUService";
    public const string ServiceDisplayName = "OpenUU Remote Desktop Host Service";
    public const string ServiceDescription =
        "Provides unattended remote access, Windows lock screen unlock (Winlogon), and UAC secure desktop control for OpenUU.";

    public const string PipeName = "OpenUU.HostService.v1";
    public const string HostStopEventName = @"Global\OpenUU.ServiceHost.Stop.v1";
    public const string TriggerSasEventName = @"Global\OpenUU.Service.TriggerSAS.v1";

    public static string ProgramDataConfigDir
    {
        get
        {
            string baseDir = Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData);
            if (string.IsNullOrWhiteSpace(baseDir))
                baseDir = Environment.GetEnvironmentVariable("ProgramData") ?? @"C:\ProgramData";
            return Path.Combine(baseDir, "OpenUU");
        }
    }

    public static string ProgramDataCacheDir => Path.Combine(ProgramDataConfigDir, "cache");
    public static string ProgramDataLogDir => Path.Combine(ProgramDataConfigDir, "Logs");
    public static string ServiceHostConfigPath => Path.Combine(ProgramDataConfigDir, "service_host_config.json");
    public static string ServiceSupervisorLogPath => Path.Combine(ProgramDataLogDir, "service.log");

    public static void EnsureProgramDataDirectories()
    {
        Directory.CreateDirectory(ProgramDataConfigDir);
        Directory.CreateDirectory(ProgramDataCacheDir);
        Directory.CreateDirectory(ProgramDataLogDir);

        try
        {
            var dirInfo = new DirectoryInfo(ProgramDataConfigDir);
            var sec = dirInfo.GetAccessControl();
            sec.SetAccessRuleProtection(isProtected: true, preserveInheritance: false);
            sec.AddAccessRule(new FileSystemAccessRule(
                new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null),
                FileSystemRights.FullControl,
                InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit,
                PropagationFlags.None,
                AccessControlType.Allow
            ));
            sec.AddAccessRule(new FileSystemAccessRule(
                new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null),
                FileSystemRights.FullControl,
                InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit,
                PropagationFlags.None,
                AccessControlType.Allow
            ));
            dirInfo.SetAccessControl(sec);
        }
        catch
        {
            // Keep existing ACL if running without privilege to rewrite security descriptors.
        }
    }

    /// <summary>
    /// One-time migration preserving an existing user's 9-digit Device Code, keys, trusted peers,
    /// and Host PIN when enabling Windows Service Mode for the first time.
    /// </summary>
    public static void MigrateUserConfigToProgramDataIfNeeded(string? explicitUserConfigDir = null)
    {
        EnsureProgramDataDirectories();

        string userDir = !string.IsNullOrWhiteSpace(explicitUserConfigDir)
            ? explicitUserConfigDir.Trim()
            : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OpenUU");

        if (string.Equals(
                Path.GetFullPath(userDir).TrimEnd(Path.DirectorySeparatorChar),
                Path.GetFullPath(ProgramDataConfigDir).TrimEnd(Path.DirectorySeparatorChar),
                StringComparison.OrdinalIgnoreCase))
        {
            return;
        }

        string srcIdentity = Path.Combine(userDir, "identity.json");
        string dstIdentity = Path.Combine(ProgramDataConfigDir, "identity.json");
        if (!File.Exists(dstIdentity) && File.Exists(srcIdentity))
        {
            try
            {
                File.Copy(srcIdentity, dstIdentity, overwrite: false);
            }
            catch
            {
            }
        }

        string srcPrefs = Path.Combine(userDir, "windows_prefs.json");
        if (!File.Exists(ServiceHostConfigPath) && File.Exists(srcPrefs))
        {
            try
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(srcPrefs, Encoding.UTF8));
                var root = doc.RootElement;
                var cfg = new ServiceHostConfigModel();

                if (root.TryGetProperty("HostPin", out var hp) && hp.ValueKind == JsonValueKind.String && !string.IsNullOrWhiteSpace(hp.GetString()))
                    cfg.HostPin = hp.GetString()!.Trim();
                if (root.TryGetProperty("TargetFps", out var fps) && fps.TryGetInt32(out int f) && f is 30 or 45 or 60)
                    cfg.TargetFps = f;
                if (root.TryGetProperty("DynamicRes", out var dr) && (dr.ValueKind == JsonValueKind.True || dr.ValueKind == JsonValueKind.False))
                    cfg.DynamicResolutionBoost = dr.GetBoolean();
                if (root.TryGetProperty("RemoteAudioSync", out var ra) && (ra.ValueKind == JsonValueKind.True || ra.ValueKind == JsonValueKind.False))
                    cfg.RemoteAudioEnabled = ra.GetBoolean();
                if (root.TryGetProperty("MuteHostAudio", out var ma) && (ma.ValueKind == JsonValueKind.True || ma.ValueKind == JsonValueKind.False))
                    cfg.MuteHostAudioDuringRemote = ma.GetBoolean();
                if (root.TryGetProperty("ClipboardSync", out var cs) && (cs.ValueKind == JsonValueKind.True || cs.ValueKind == JsonValueKind.False))
                    cfg.ClipboardSyncEnabled = cs.GetBoolean();
                if (root.TryGetProperty("NotificationSync", out var ns) && (ns.ValueKind == JsonValueKind.True || ns.ValueKind == JsonValueKind.False))
                    cfg.NotificationSyncEnabled = ns.GetBoolean();
                if (root.TryGetProperty("SilentClick", out var sc) && (sc.ValueKind == JsonValueKind.True || sc.ValueKind == JsonValueKind.False))
                    cfg.SilentClickMode = sc.GetBoolean();
                if (root.TryGetProperty("HoverCursor", out var hc) && (hc.ValueKind == JsonValueKind.True || hc.ValueKind == JsonValueKind.False))
                    cfg.HoverCursorSync = hc.GetBoolean();
                if (root.TryGetProperty("PreventSleep", out var ps) && (ps.ValueKind == JsonValueKind.True || ps.ValueKind == JsonValueKind.False))
                    cfg.PreventDisplaySleep = ps.GetBoolean();
                if (root.TryGetProperty("AppLanguage", out var lang) && lang.ValueKind == JsonValueKind.String && !string.IsNullOrWhiteSpace(lang.GetString()))
                    cfg.AppLanguage = lang.GetString()!.Trim();

                cfg.AutoStartHost = true;
                ServiceHostConfigStore.Save(ServiceHostConfigPath, cfg);
            }
            catch
            {
            }
        }
    }

    public static void AppendSupervisorLog(string message)
    {
        try
        {
            Directory.CreateDirectory(ProgramDataLogDir);
            string line = $"[{DateTime.Now:yyyy-MM-dd HH:mm:ss.fff}] [SVC] {message}{Environment.NewLine}";
            File.AppendAllText(ServiceSupervisorLogPath, line, Encoding.UTF8);
        }
        catch
        {
        }
    }
}

public sealed class ServiceHostConfigModel
{
    public bool AutoStartHost { get; set; } = true;
    public ushort HostPort { get; set; } = 39481;
    public string HostPin { get; set; } = "";
    public int TargetFps { get; set; } = 45;
    public bool DynamicResolutionBoost { get; set; } = true;
    public bool RemoteAudioEnabled { get; set; } = true;
    public bool MuteHostAudioDuringRemote { get; set; } = true;
    public bool ClipboardSyncEnabled { get; set; } = true;
    public bool NotificationSyncEnabled { get; set; } = true;
    public bool SilentClickMode { get; set; } = true;
    public bool HoverCursorSync { get; set; } = true;
    public bool PreventDisplaySleep { get; set; } = true;
    public string AppLanguage { get; set; } = "system";
    public WanConfigModel? WanConfig { get; set; }
}

public static class ServiceHostConfigStore
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        WriteIndented = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };

    public static ServiceHostConfigModel Load(string path)
    {
        ServiceHostConfigModel cfg = new();
        try
        {
            if (File.Exists(path))
            {
                var loaded = JsonSerializer.Deserialize<ServiceHostConfigModel>(File.ReadAllText(path, Encoding.UTF8));
                if (loaded != null) cfg = loaded;
            }
        }
        catch
        {
        }

        if (string.IsNullOrWhiteSpace(cfg.HostPin))
        {
            cfg.HostPin = Random.Shared.Next(0, 1_000_000).ToString("D6");
            Save(path, cfg);
        }
        if (cfg.HostPort == 0) cfg.HostPort = 39481;
        if (cfg.TargetFps is not (30 or 45 or 60)) cfg.TargetFps = 45;
        return cfg;
    }

    public static bool Save(string path, ServiceHostConfigModel cfg)
    {
        try
        {
            string? dir = Path.GetDirectoryName(path);
            if (!string.IsNullOrEmpty(dir))
                Directory.CreateDirectory(dir);
            string tmp = path + ".tmp";
            File.WriteAllText(tmp, JsonSerializer.Serialize(cfg, JsonOpts), Encoding.UTF8);
            File.Move(tmp, path, overwrite: true);
            return true;
        }
        catch
        {
            return false;
        }
    }
}

public sealed class ServiceHostConfigPatch
{
    [JsonPropertyName("auto_start_host")] public bool? AutoStartHost { get; set; }
    [JsonPropertyName("host_port")] public ushort? HostPort { get; set; }
    [JsonPropertyName("host_pin")] public string? HostPin { get; set; }
    [JsonPropertyName("target_fps")] public int? TargetFps { get; set; }
    [JsonPropertyName("dynamic_res")] public bool? DynamicResolutionBoost { get; set; }
    [JsonPropertyName("remote_audio")] public bool? RemoteAudioEnabled { get; set; }
    [JsonPropertyName("mute_host_audio")] public bool? MuteHostAudioDuringRemote { get; set; }
    [JsonPropertyName("clipboard_sync")] public bool? ClipboardSyncEnabled { get; set; }
    [JsonPropertyName("notification_sync")] public bool? NotificationSyncEnabled { get; set; }
    [JsonPropertyName("silent_click")] public bool? SilentClickMode { get; set; }
    [JsonPropertyName("hover_cursor")] public bool? HoverCursorSync { get; set; }
    [JsonPropertyName("prevent_sleep")] public bool? PreventDisplaySleep { get; set; }
    [JsonPropertyName("app_language")] public string? AppLanguage { get; set; }
    [JsonPropertyName("wan_config")] public WanConfigModel? WanConfig { get; set; }
}

public sealed class ServiceLogEntryDto
{
    [JsonPropertyName("id")] public ulong Id { get; set; }
    [JsonPropertyName("level")] public int Level { get; set; }
    [JsonPropertyName("category")] public string Category { get; set; } = "";
    [JsonPropertyName("formatted")] public string Formatted { get; set; } = "";
}

public sealed class ServiceHostStatusDto
{
    [JsonPropertyName("is_host_running")] public bool IsHostRunning { get; set; }
    [JsonPropertyName("running_as_system")] public bool RunningAsSystem { get; set; }
    [JsonPropertyName("session_id")] public int SessionId { get; set; }
    [JsonPropertyName("active_desktop")] public string ActiveDesktop { get; set; } = "Default";
    [JsonPropertyName("active_stream_count")] public int ActiveStreamCount { get; set; }
    [JsonPropertyName("host_port")] public ushort HostPort { get; set; } = 39481;
    [JsonPropertyName("host_pin")] public string HostPin { get; set; } = "";
    [JsonPropertyName("auto_start_host")] public bool AutoStartHost { get; set; } = true;
    [JsonPropertyName("device_code")] public string DeviceCode { get; set; } = "";
    [JsonPropertyName("formatted_code")] public string FormattedCode { get; set; } = "--- --- ---";
    [JsonPropertyName("host_ticket")] public string HostTicket { get; set; } = "";
    [JsonPropertyName("raw_coord_status")] public string RawCoordStatus { get; set; } = "";
    [JsonPropertyName("host_link_badge")] public string HostLinkBadge { get; set; } = "";
    [JsonPropertyName("last_status_log")] public string LastStatusLog { get; set; } = "";
    [JsonPropertyName("wan_config")] public WanConfigModel WanConfig { get; set; } = new();
    [JsonPropertyName("trusted_peers")] public List<TrustedPeerModel> TrustedPeers { get; set; } = new();
    [JsonPropertyName("recent_logs")] public List<ServiceLogEntryDto> RecentLogs { get; set; } = new();
}

public sealed class ServiceIpcRequest
{
    [JsonPropertyName("cmd")] public string Cmd { get; set; } = "";
    [JsonPropertyName("port")] public ushort? Port { get; set; }
    [JsonPropertyName("pin")] public string? Pin { get; set; }
    [JsonPropertyName("strong")] public bool? Strong { get; set; }
    [JsonPropertyName("device_id")] public string? DeviceId { get; set; }
    [JsonPropertyName("since_log_id")] public ulong? SinceLogId { get; set; }
    [JsonPropertyName("config")] public ServiceHostConfigPatch? Config { get; set; }
}

public sealed class ServiceIpcResponse
{
    [JsonPropertyName("ok")] public bool Ok { get; set; }
    [JsonPropertyName("error")] public string? Error { get; set; }
    [JsonPropertyName("status")] public ServiceHostStatusDto? Status { get; set; }
}

public static class ServiceIpcClient
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };

    public static async Task<ServiceIpcResponse?> SendAsync(ServiceIpcRequest req, int timeoutMs = 1500, CancellationToken ct = default)
    {
        try
        {
            using var pipe = new NamedPipeClientStream(
                ".",
                OpenUUServiceConstants.PipeName,
                PipeDirection.InOut,
                PipeOptions.Asynchronous
            );
            using var timeoutCts = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeoutCts.CancelAfter(timeoutMs);

            await pipe.ConnectAsync(timeoutCts.Token).ConfigureAwait(false);

            string reqJson = JsonSerializer.Serialize(req, JsonOpts);
            using var writer = new StreamWriter(pipe, new UTF8Encoding(false), leaveOpen: true) { AutoFlush = true };
            using var reader = new StreamReader(pipe, Encoding.UTF8, detectEncodingFromByteOrderMarks: false, leaveOpen: true);

            await writer.WriteLineAsync(reqJson.AsMemory(), timeoutCts.Token).ConfigureAwait(false);
            string? line = await reader.ReadLineAsync(timeoutCts.Token).ConfigureAwait(false);
            if (string.IsNullOrWhiteSpace(line))
                return null;

            return JsonSerializer.Deserialize<ServiceIpcResponse>(line, JsonOpts);
        }
        catch
        {
            return null;
        }
    }

    public static ServiceIpcResponse? SendSync(ServiceIpcRequest req, int timeoutMs = 1500)
    {
        try
        {
            return SendAsync(req, timeoutMs).GetAwaiter().GetResult();
        }
        catch
        {
            return null;
        }
    }

    public static Task<ServiceIpcResponse?> GetStatusAsync(ulong sinceLogId = 0, int timeoutMs = 1200)
        => SendAsync(new ServiceIpcRequest { Cmd = "get_status", SinceLogId = sinceLogId }, timeoutMs);
}
