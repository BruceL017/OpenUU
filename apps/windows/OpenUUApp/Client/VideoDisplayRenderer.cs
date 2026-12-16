using System.Diagnostics;
using System.Threading.Channels;
using System.Windows;
using System.Windows.Media;
using System.Windows.Media.Imaging;

namespace OpenUU.Client;

using OpenUU.Shared;

/// <summary>
/// Lock-protected router that dispatches incoming QUIC video packets directly to each remote window's
/// dedicated <see cref="VideoDisplayRenderer"/> decode queue without blocking the UI thread.
/// </summary>
public sealed class FastVideoRouter : IDisposable
{
    private sealed class Entry
    {
        public required VideoDisplayRenderer Renderer { get; init; }
        public ushort Width { get; set; }
        public ushort Height { get; set; }
    }

    private readonly object _lock = new();
    private readonly Dictionary<uint, Entry> _entries = new();
    private readonly HashSet<uint> _suppressedWindowIds = new();
    private bool _isWanMode;

    public Action<uint>? OnHevcUnsupported { get; set; }

    public void SetWanJitterMode(bool enabled)
    {
        List<VideoDisplayRenderer> renderers;
        lock (_lock)
        {
            _isWanMode = enabled;
            renderers = _entries.Values.Select(e => e.Renderer).ToList();
        }
        foreach (var r in renderers)
            r.SetWanJitterMode(enabled);
    }

    public VideoDisplayRenderer RendererFor(uint windowId)
    {
        lock (_lock)
        {
            _suppressedWindowIds.Remove(windowId);
            if (_entries.TryGetValue(windowId, out var existing))
                return existing.Renderer;

            var created = new VideoDisplayRenderer();
            created.SetWanJitterMode(_isWanMode);
            created.OnHevcUnsupported = wid => OnHevcUnsupported?.Invoke(wid);
            _entries[windowId] = new Entry { Renderer = created, Width = 0, Height = 0 };
            return created;
        }
    }

    public bool RouteAndEnqueue(EncodedVideoPacket packet)
    {
        VideoDisplayRenderer target;
        bool needsWindowSync = false;

        lock (_lock)
        {
            if (_suppressedWindowIds.Contains(packet.WindowId))
                return false;

            if (_entries.TryGetValue(packet.WindowId, out var existing))
            {
                if (existing.Width != packet.Width || existing.Height != packet.Height)
                {
                    existing.Width = packet.Width;
                    existing.Height = packet.Height;
                    needsWindowSync = true;
                }
                target = existing.Renderer;
            }
            else
            {
                var created = new VideoDisplayRenderer();
                created.SetWanJitterMode(_isWanMode);
                created.OnHevcUnsupported = wid => OnHevcUnsupported?.Invoke(wid);
                _entries[packet.WindowId] = new Entry
                {
                    Renderer = created,
                    Width = packet.Width,
                    Height = packet.Height
                };
                target = created;
                needsWindowSync = true;
                OpenUULogger.Shared.Debug("VIDEO", $"first_rx win={packet.WindowId} codec={packet.Codec} flags={packet.Flags} len={packet.Data.Length}");
            }
        }

        target.Enqueue(packet);
        return needsWindowSync;
    }

    public void Suppress(uint windowId)
    {
        VideoDisplayRenderer? removed = null;
        lock (_lock)
        {
            _suppressedWindowIds.Add(windowId);
            if (_entries.Remove(windowId, out var entry))
                removed = entry.Renderer;
        }
        removed?.Dispose();
    }

    public void Unsuppress(uint windowId)
    {
        lock (_lock)
        {
            _suppressedWindowIds.Remove(windowId);
        }
    }

    public void UnsuppressAll()
    {
        lock (_lock)
        {
            _suppressedWindowIds.Clear();
        }
    }

    public void Unregister(uint windowId)
    {
        VideoDisplayRenderer? removed = null;
        lock (_lock)
        {
            if (_entries.Remove(windowId, out var entry))
                removed = entry.Renderer;
        }
        removed?.Dispose();
    }

    public void Clear()
    {
        List<VideoDisplayRenderer> all;
        lock (_lock)
        {
            all = _entries.Values.Select(e => e.Renderer).ToList();
            _entries.Clear();
            _suppressedWindowIds.Clear();
        }
        foreach (var r in all)
            r.Dispose();
    }

    public void Dispose() => Clear();
}

/// <summary>
/// Low-latency Media Foundation / D3D11VA H.264 &amp; HEVC Annex-B decoder (<c>openuu_win_media.dll</c>) that decodes on
/// a dedicated background worker and presents onto dual non-blocking WPF <see cref="WriteableBitmap"/> buffers.
/// </summary>
public sealed class VideoDisplayRenderer : IDisposable
{
    private readonly Channel<EncodedVideoPacket> _channel;
    private readonly CancellationTokenSource _cts = new();
    private readonly Task _workerTask;

    private WriteableBitmap? _bitmap;
    private WriteableBitmap? _spareBitmap;
    private System.Windows.Threading.DispatcherTimer? _presentRetry;
    private long _publishedAt; // Guarded by _stagingLock; 0 means no pending frame to present.
    private long _uiCopies;
    private long _uiBusyRetries;
    private long _publishToUnlockUs;
    private long _droppedPresents;
    private volatile bool _isWanMode;
    private volatile bool _disposed;
    private volatile int _uiPresentPending;

    private struct FrameBuffer
    {
        public byte[] Data;
        public int Width;
        public int Height;
    }

    // Triple-buffered BGRA handoff so the decode worker and UI thread never serialize on a shared full-frame memcpy:
    //   _decode    : owned exclusively by the decode thread
    //   _published : single-slot latest-frame mailbox, swapped in O(1) under _stagingLock
    //   _present   : owned exclusively by the UI thread while copying into a WriteableBitmap
    private FrameBuffer _decode;
    private FrameBuffer _published;
    private FrameBuffer _present;
    private int _lastDecodedW;
    private int _lastDecodedH;
    private readonly object _stagingLock = new();

    private static int _hevcProbeState = -1; // -1 = unknown, 0 = unsupported, 1 = supported

    /// <summary>
    /// Probes once whether Windows Media Foundation can instantiate an HEVC (codec=2) video decoder.
    /// </summary>
    public static bool ProbeHevcDecoderSupported()
    {
        int cached = Volatile.Read(ref _hevcProbeState);
        if (cached >= 0) return cached == 1;

        bool supported = false;
        try
        {
            OpenUUNativeMethods.openuu_media_startup();
            IntPtr dec = OpenUUNativeMethods.openuu_decoder_create(2);
            if (dec != IntPtr.Zero)
            {
                OpenUUNativeMethods.openuu_decoder_destroy(dec);
                supported = true;
            }
        }
        catch
        {
            supported = false;
        }

        Volatile.Write(ref _hevcProbeState, supported ? 1 : 0);
        OpenUULogger.Shared.Info("VIDEO", $"HEVC decoder capability probe: supported={supported}");
        return supported;
    }

    public static void MarkHevcDecoderUnsupported()
    {
        Volatile.Write(ref _hevcProbeState, 0);
    }

    private long _totalDecodedFrames;
    private int _hevcFallbackActive;
    public long TotalDecodedFrames => Interlocked.Read(ref _totalDecodedFrames);
    public long DroppedPresents => Interlocked.Read(ref _droppedPresents);
    public bool IsHevcFallbackActive => Volatile.Read(ref _hevcFallbackActive) != 0;

    public Action<WriteableBitmap>? OnBitmapReplaced { get; set; }
    public Action<VideoStreamTelemetry>? OnTelemetryUpdated { get; set; }
    public Action<uint>? OnRequestKeyframe { get; set; }
    public Action<uint>? OnHevcUnsupported { get; set; }

    public WriteableBitmap? CurrentBitmap => _bitmap;

    public VideoDisplayRenderer()
    {
        _channel = Channel.CreateBounded<EncodedVideoPacket>(new BoundedChannelOptions(96)
        {
            FullMode = BoundedChannelFullMode.Wait,
            SingleReader = true,
            SingleWriter = false
        });
        _workerTask = Task.Factory.StartNew(
            DecodeLoopAsync,
            _cts.Token,
            TaskCreationOptions.LongRunning,
            TaskScheduler.Default
        ).Unwrap();
    }

    public void SetWanJitterMode(bool enabled) => _isWanMode = enabled;

    public void Enqueue(EncodedVideoPacket packet)
    {
        if (_disposed) return;
        packet.ArrivalUnixUs = (DateTime.UtcNow.Ticks - DateTime.UnixEpoch.Ticks) / 10;
        _channel.Writer.TryWrite(packet);
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _channel.Writer.TryComplete();
        _cts.Cancel();
        var app = System.Windows.Application.Current;
        app?.Dispatcher?.BeginInvoke(() =>
        {
            _presentRetry?.Stop();
            _presentRetry = null;
        });
    }

    private async Task DecodeLoopAsync()
    {
        OpenUUNativeMethods.openuu_media_startup();

        // Optional A/B measurement controls:
        //   OPENUU_CONVERT_MODE=0|1|2 -> auto / scalar / AVX2
        //   OPENUU_CONVERT_AB=1       -> alternate scalar & AVX2 every 600 frames and log averages
        int pinnedMode = -1;
        var modeEnv = Environment.GetEnvironmentVariable("OPENUU_CONVERT_MODE");
        if (!string.IsNullOrEmpty(modeEnv) && int.TryParse(modeEnv, out int parsedMode) && parsedMode is >= 0 and <= 2)
            pinnedMode = parsedMode;
        bool abMode = Environment.GetEnvironmentVariable("OPENUU_CONVERT_AB") == "1";
        if (pinnedMode >= 0)
        {
            OpenUUNativeMethods.openuu_media_set_convert_mode(pinnedMode);
            OpenUULogger.Shared.Debug("VIDEO", $"convert_mode pinned={pinnedMode}");
        }
        else if (abMode)
        {
            OpenUUNativeMethods.openuu_media_set_convert_mode(1);
            OpenUULogger.Shared.Debug("VIDEO", "convert_mode A/B enabled, starting with scalar");
        }

        IntPtr decoder = IntPtr.Zero;
        byte activeCodec = 0;
        bool hevcCreateFailed = false;
        bool hevcFallbackReported = false;
        int consecutiveHevcKeyframeErrors = 0;

        var sw = Stopwatch.StartNew();
        long statsWindowStartMs = 0;
        int statsFramesInWindow = 0;
        long statsBytesInWindow = 0;
        double statsDecodeMsSum = 0;
        double statsMftMsSum = 0;
        double statsNv12CopyMsSum = 0;
        double statsConvertMsSum = 0;
        int statsAvx2Frames = 0;
        int statsHwFrames = 0;
        double statsHwGpuMsSum = 0;
        double statsHwReadbackMsSum = 0;
        string lastHwFallbackReason = string.Empty;
        bool hwFallbackLogged = false;
        byte[] hwReasonBuf = new byte[96];
        int statsSkippedFrames = 0;
        long lastArrivalMs = 0;
        int maxGapMsInWindow = 0;
        ulong firstHostPtsUs = 0;
        ulong lastHostPtsUs = 0;

        int abFrames = 0;
        int abCurrentMode = 1;
        double[] abConvertSum = new double[3];
        int[] abConvertCount = new int[3];
        int statsPtsStep33 = 0;
        int statsPtsStepBig = 0;
        int statsPtsGapMaxMs = 0;
        var queueWaitSamples = new List<double>(128);

        try
        {
            var reader = _channel.Reader;
            while (await reader.WaitToReadAsync(_cts.Token).ConfigureAwait(false))
            {
                // Drain burst queue: if a newer IDR keyframe is already queued behind old frames, jump straight to it!
                var batch = new List<EncodedVideoPacket>(8);
                while (reader.TryRead(out var pkt))
                    batch.Add(pkt);

                int startIdx = 0;
                int maxBurst = _isWanMode ? 5 : 3;
                if (batch.Count > maxBurst)
                {
                    for (int i = batch.Count - 1; i > 0; i--)
                    {
                        if ((batch[i].Flags & 0x01) != 0)
                        {
                            statsSkippedFrames += i;
                            startIdx = i;
                            break;
                        }
                    }
                }

                for (int i = startIdx; i < batch.Count; i++)
                {
                    if (_cts.IsCancellationRequested) break;
                    var packet = batch[i];
                    if (packet.Data.Length == 0) continue;

                    byte pktCodec = packet.Codec == 2 ? (byte)2 : (byte)1;

                    // Deduplicate repeated HEVC packets after decoder creation/decode fallback has already fired
                    if (pktCodec == 2 && hevcCreateFailed)
                        continue;

                    if (pktCodec == 1 && hevcCreateFailed)
                    {
                        hevcCreateFailed = false;
                        consecutiveHevcKeyframeErrors = 0;
                        Volatile.Write(ref _hevcFallbackActive, 0);
                    }

                    if (decoder == IntPtr.Zero || activeCodec != pktCodec)
                    {
                        if (decoder != IntPtr.Zero)
                        {
                            OpenUUNativeMethods.openuu_decoder_destroy(decoder);
                            decoder = IntPtr.Zero;
                        }
                        activeCodec = pktCodec;
                        decoder = OpenUUNativeMethods.openuu_decoder_create(activeCodec);
                        if (decoder == IntPtr.Zero)
                        {
                            if (activeCodec == 2)
                            {
                                hevcCreateFailed = true;
                                Volatile.Write(ref _hevcFallbackActive, 1);
                                MarkHevcDecoderUnsupported();
                                if (!hevcFallbackReported)
                                {
                                    hevcFallbackReported = true;
                                    OpenUULogger.Shared.Warn("VIDEO", L10n.T("video.hevc_missing"));
                                    OnHevcUnsupported?.Invoke(packet.WindowId);
                                }
                            }
                            continue;
                        }
                    }

                    long decodeStartUnixUs = (DateTime.UtcNow.Ticks - DateTime.UnixEpoch.Ticks) / 10;
                    double t0 = sw.Elapsed.TotalMilliseconds;
                    int rc = DecodeNativePacket(decoder, packet, out int decW, out int decH);

                    double decodeMs = Math.Max(0.01, sw.Elapsed.TotalMilliseconds - t0);

                    OpenUUNativeMethods.openuu_decoder_get_last_timing(
                        decoder,
                        out double stageMftMs,
                        out double stageNv12CopyMs,
                        out double stageConvertMs,
                        out int stageAvx2,
                        out int stageFullRange
                    );

                    int stageUsedHw;
                    double stageHwGpuMs;
                    double stageHwReadbackMs;
                    unsafe
                    {
                        fixed (byte* reasonPtr = hwReasonBuf)
                        {
                            OpenUUNativeMethods.openuu_decoder_get_last_hw_info(
                                decoder,
                                out stageUsedHw,
                                out stageHwGpuMs,
                                out stageHwReadbackMs,
                                reasonPtr,
                                hwReasonBuf.Length
                            );
                        }
                    }

                    if (stageUsedHw == 0)
                    {
                        int reasonLen = 0;
                        while (reasonLen < hwReasonBuf.Length && hwReasonBuf[reasonLen] != 0) reasonLen++;
                        if (reasonLen > 0)
                            lastHwFallbackReason = System.Text.Encoding.ASCII.GetString(hwReasonBuf, 0, reasonLen);
                    }

                    if (rc < 0)
                    {
                        if (activeCodec == 2 && Interlocked.Read(ref _totalDecodedFrames) == 0 && (packet.Flags & 0x01) != 0)
                        {
                            consecutiveHevcKeyframeErrors++;
                            if (consecutiveHevcKeyframeErrors >= 3)
                            {
                                OpenUUNativeMethods.openuu_decoder_destroy(decoder);
                                decoder = IntPtr.Zero;
                                hevcCreateFailed = true;
                                Volatile.Write(ref _hevcFallbackActive, 1);
                                MarkHevcDecoderUnsupported();
                                if (!hevcFallbackReported)
                                {
                                    hevcFallbackReported = true;
                                    OpenUULogger.Shared.Warn("VIDEO", L10n.T("video.hevc_missing"));
                                    OnHevcUnsupported?.Invoke(packet.WindowId);
                                }
                                continue;
                            }
                        }
                        OnRequestKeyframe?.Invoke(packet.WindowId);
                        continue;
                    }

                    if (rc == 1 && decW > 0 && decH > 0)
                    {
                        consecutiveHevcKeyframeErrors = 0;
                        Volatile.Write(ref _hevcFallbackActive, 0);
                        long total = Interlocked.Increment(ref _totalDecodedFrames);

                        statsMftMsSum += stageMftMs;
                        statsNv12CopyMsSum += stageNv12CopyMs;
                        statsConvertMsSum += stageConvertMs;
                        if (stageAvx2 != 0) statsAvx2Frames++;

                        if (stageUsedHw != 0)
                        {
                            statsHwFrames++;
                            statsHwGpuMsSum += stageHwGpuMs;
                            statsHwReadbackMsSum += stageHwReadbackMs;
                        }
                        else if (!hwFallbackLogged && lastHwFallbackReason.Length > 0)
                        {
                            hwFallbackLogged = true;
                            OpenUULogger.Shared.Debug("VIDEO", $"win={packet.WindowId} hwdecode_unavailable reason={lastHwFallbackReason}");
                        }

                        if (abMode)
                        {
                            abConvertSum[abCurrentMode] += stageConvertMs;
                            abConvertCount[abCurrentMode]++;
                            if (++abFrames >= 600)
                            {
                                OpenUULogger.Shared.Debug(
                                    "VIDEO",
                                    $"convert_ab mode={(abCurrentMode == 2 ? "avx2" : "scalar")} frames={abConvertCount[abCurrentMode]} " +
                                    $"avgConvertMs={(abConvertCount[abCurrentMode] > 0 ? abConvertSum[abCurrentMode] / abConvertCount[abCurrentMode] : 0):F2}"
                                );
                                abFrames = 0;
                                abCurrentMode = abCurrentMode == 2 ? 1 : 2;
                                OpenUUNativeMethods.openuu_media_set_convert_mode(abCurrentMode);
                            }
                        }

                        if (total == 1 || total == 5 || total % 60 == 0)
                        {
                            OpenUULogger.Shared.Debug(
                                "VIDEO",
                                $"win={packet.WindowId} decoded_frames={total} res={decW}x{decH} decodeMs={decodeMs:F2} " +
                                $"mftMs={stageMftMs:F2} nv12CopyMs={stageNv12CopyMs:F2} convertMs={stageConvertMs:F2} " +
                                $"hw={stageUsedHw} avx2={stageAvx2} fullRange={stageFullRange} " +
                                $"droppedPresents={Interlocked.Read(ref _droppedPresents)}"
                            );
                        }

                        ScheduleUiPresent();

                        long nowMs = sw.ElapsedMilliseconds;
                        if (statsWindowStartMs == 0)
                            statsWindowStartMs = nowMs;
                        if (lastArrivalMs > 0)
                        {
                            int gap = (int)(nowMs - lastArrivalMs);
                            if (gap is > 0 and < 1500)
                                maxGapMsInWindow = Math.Max(maxGapMsInWindow, gap);
                        }
                        lastArrivalMs = nowMs;

                        if (packet.TimestampUs > 0)
                        {
                            if (lastHostPtsUs > 0)
                            {
                                int ptsGapMs = (int)(((long)packet.TimestampUs - (long)lastHostPtsUs) / 1000);
                                if (ptsGapMs >= 25)
                                {
                                    if (ptsGapMs <= 40) statsPtsStep33++;
                                    else statsPtsStepBig++;
                                }
                                if (ptsGapMs > statsPtsGapMaxMs) statsPtsGapMaxMs = ptsGapMs;
                            }
                            if (firstHostPtsUs == 0) firstHostPtsUs = packet.TimestampUs;
                            lastHostPtsUs = packet.TimestampUs;
                        }

                        statsFramesInWindow++;
                        statsBytesInWindow += packet.Data.Length;
                        statsDecodeMsSum += decodeMs;
                        if (packet.ArrivalUnixUs > 0)
                            queueWaitSamples.Add((decodeStartUnixUs - packet.ArrivalUnixUs) / 1000.0);

                        double elapsedSec = (nowMs - statsWindowStartMs) / 1000.0;
                        if (elapsedSec >= 0.45)
                        {
                            int fps = (int)Math.Round(statsFramesInWindow / elapsedSec);
                            int hostFps = fps;
                            if (lastHostPtsUs > firstHostPtsUs && statsFramesInWindow > 1)
                            {
                                double hostSpan = (lastHostPtsUs - firstHostPtsUs) / 1_000_000.0;
                                if (hostSpan > 0.05)
                                    hostFps = (int)Math.Round((statsFramesInWindow - 1) / hostSpan);
                            }
                            double mbps = (statsBytesInWindow * 8.0) / (elapsedSec * 1_000_000.0);
                            double avgDec = statsDecodeMsSum / Math.Max(1, statsFramesInWindow);
                            int logW = Math.Max(1, packet.Width / 2);
                            int logH = Math.Max(1, packet.Height / 2);
                            double scale = (double)decW / logW;

                            var snap = new VideoStreamTelemetry(
                                CodecName: packet.Codec == 2 ? "HEVC" : "H.264",
                                Fps: fps,
                                HostFps: hostFps,
                                MaxGapMs: maxGapMsInWindow,
                                BitrateMbps: mbps,
                                EncodedWidth: decW,
                                EncodedHeight: decH,
                                LogicalWidth: logW,
                                LogicalHeight: logH,
                                ScaleRatio: scale,
                                AvgDecodeMs: avgDec,
                                LastFrameBytes: packet.Data.Length,
                                IsLastKeyframe: (packet.Flags & 0x01) != 0,
                                SkippedBurstFrames: statsSkippedFrames,
                                UpdatedAtTicks: Stopwatch.GetTimestamp(),
                                IsHardwareDecode: statsHwFrames > 0
                            );

                            int winFrames = Math.Max(1, statsFramesInWindow);
                            queueWaitSamples.Sort();
                            int qw95 = Math.Min(queueWaitSamples.Count - 1, (int)(queueWaitSamples.Count * 0.95));
                            string queueWaitMs = queueWaitSamples.Count > 0
                                ? $"{queueWaitSamples[queueWaitSamples.Count / 2]:F1}/{queueWaitSamples[qw95]:F1}"
                                : "-";
                            OpenUULogger.Shared.Debug(
                                "VIDEO",
                                $"win={packet.WindowId} stage_avg n={statsFramesInWindow} fps={fps} " +
                                $"decodeMs={avgDec:F2} mftMs={statsMftMsSum / winFrames:F2} " +
                                $"nv12CopyMs={statsNv12CopyMsSum / winFrames:F2} convertMs={statsConvertMsSum / winFrames:F2} " +
                                $"avx2Frames={statsAvx2Frames} hwFrames={statsHwFrames} " +
                                $"hwGpuMs={(statsHwFrames > 0 ? statsHwGpuMsSum / statsHwFrames : 0):F2} " +
                                $"hwReadbackMs={(statsHwFrames > 0 ? statsHwReadbackMsSum / statsHwFrames : 0):F2} " +
                                $"droppedPresents={Interlocked.Read(ref _droppedPresents)} " +
                                $"uiCopies={Interlocked.Read(ref _uiCopies)} uiBusyRetries={Interlocked.Read(ref _uiBusyRetries)} " +
                                $"uiPublishToUnlockTotalUs={Interlocked.Read(ref _publishToUnlockUs)} " +
                                $"ptsStep33={statsPtsStep33} ptsStepBig={statsPtsStepBig} ptsGapMaxMs={statsPtsGapMaxMs} " +
                                $"queueWaitMsP50/P95={queueWaitMs}" +
                                (statsHwFrames == 0 && lastHwFallbackReason.Length > 0 ? $" hwReason={lastHwFallbackReason}" : string.Empty)
                            );

                            statsWindowStartMs = nowMs;
                            statsFramesInWindow = 0;
                            statsBytesInWindow = 0;
                            statsDecodeMsSum = 0;
                            statsMftMsSum = 0;
                            statsNv12CopyMsSum = 0;
                            statsConvertMsSum = 0;
                            statsAvx2Frames = 0;
                            statsHwFrames = 0;
                            statsHwGpuMsSum = 0;
                            statsHwReadbackMsSum = 0;
                            maxGapMsInWindow = 0;
                            firstHostPtsUs = 0;
                            lastHostPtsUs = 0;
                            statsPtsStep33 = 0;
                            statsPtsStepBig = 0;
                            statsPtsGapMaxMs = 0;
                            queueWaitSamples.Clear();

                            OnTelemetryUpdated?.Invoke(snap);
                        }
                    }
                }
            }
        }
        catch (OperationCanceledException)
        {
        }
        catch (Exception ex)
        {
            OpenUULogger.Shared.Error("VIDEO", $"DecodeLoop exception: {ex}");
        }
        finally
        {
            if (decoder != IntPtr.Zero)
                OpenUUNativeMethods.openuu_decoder_destroy(decoder);
        }
    }

    private void ScheduleUiPresent()
    {
        if (_disposed) return;
        if (Interlocked.Exchange(ref _uiPresentPending, 1) != 0)
        {
            // An earlier UI present callback is already queued and will consume the latest _published frame.
            Interlocked.Increment(ref _droppedPresents);
            return;
        }

        var app = System.Windows.Application.Current;
        if (app?.Dispatcher == null)
        {
            Interlocked.Exchange(ref _uiPresentPending, 0);
            return;
        }

        app.Dispatcher.BeginInvoke(System.Windows.Threading.DispatcherPriority.Render, PresentLatest);
    }

    private void PresentLatest()
    {
        _presentRetry?.Stop();
        if (_disposed)
        {
            Interlocked.Exchange(ref _uiPresentPending, 0);
            return;
        }

        // Fast check before touching WriteableBitmap locks in case a prior callback already consumed the publication.
        lock (_stagingLock)
        {
            if (_publishedAt == 0 || _published.Data == null || _published.Width <= 0 || _published.Height <= 0)
            {
                Interlocked.Exchange(ref _uiPresentPending, 0);
                return;
            }
        }

        // Never block the UI Dispatcher waiting on a WriteableBitmap still held by WPF's render thread
        // (blocking here stalls keyboard/mouse input events on the same Dispatcher, especially on Tier 0 / 4K60).
        var target = _bitmap;
        var noWait = new Duration(TimeSpan.Zero);
        if (target != null && !target.TryLock(noWait))
        {
            target = _spareBitmap;
            if (target != null && !target.TryLock(noWait))
            {
                // Keep _uiPresentPending = 1 and yield the UI thread; retry after ~4 ms so even the final frame is shown.
                Interlocked.Increment(ref _uiBusyRetries);
                if (_presentRetry == null)
                {
                    _presentRetry = new System.Windows.Threading.DispatcherTimer(System.Windows.Threading.DispatcherPriority.Render)
                    {
                        Interval = TimeSpan.FromMilliseconds(4)
                    };
                    _presentRetry.Tick += (_, _) => PresentLatest();
                }
                _presentRetry.Start();
                return;
            }
        }

        long publishedAt;
        try
        {
            FrameBuffer frame;
            lock (_stagingLock)
            {
                Interlocked.Exchange(ref _uiPresentPending, 0);
                if (_publishedAt == 0 || _disposed || _published.Data == null ||
                    _published.Width <= 0 || _published.Height <= 0 ||
                    _published.Data.Length < (long)_published.Width * _published.Height * 4)
                {
                    return;
                }
                publishedAt = _publishedAt;
                _publishedAt = 0;
                (_present, _published) = (_published, _present);
                frame = _present;
            }

            int w = frame.Width;
            int h = frame.Height;
            if (target == null || target.PixelWidth != w || target.PixelHeight != h)
            {
                target?.Unlock();
                target = null;
                var fresh = new WriteableBitmap(w, h, 96, 96, PixelFormats.Bgra32, null);
                fresh.Lock(); // Unattached bitmap: Lock() succeeds immediately without contention.
                target = fresh;
            }

            unsafe
            {
                int srcStride = w * 4;
                int dstStride = target.BackBufferStride;
                byte* pDst = (byte*)target.BackBuffer;
                fixed (byte* pSrc = frame.Data)
                {
                    if (srcStride == dstStride)
                    {
                        Buffer.MemoryCopy(pSrc, pDst, (long)dstStride * h, (long)srcStride * h);
                    }
                    else
                    {
                        for (int y = 0; y < h; y++)
                        {
                            Buffer.MemoryCopy(
                                pSrc + (long)y * srcStride,
                                pDst + (long)y * dstStride,
                                dstStride,
                                srcStride
                            );
                        }
                    }
                }
            }
            target.AddDirtyRect(new Int32Rect(0, 0, w, h));
        }
        finally
        {
            target?.Unlock();
        }

        Interlocked.Increment(ref _uiCopies);
        Interlocked.Add(ref _publishToUnlockUs, (long)Stopwatch.GetElapsedTime(publishedAt).TotalMicroseconds);

        if (target != null && !ReferenceEquals(_bitmap, target))
        {
            _spareBitmap = _bitmap != null && _bitmap.PixelWidth == target.PixelWidth && _bitmap.PixelHeight == target.PixelHeight
                ? _bitmap
                : null;
            _bitmap = target;
            OnBitmapReplaced?.Invoke(target);
        }
    }

    private unsafe int DecodeNativePacket(IntPtr decoder, EncodedVideoPacket packet, out int decW, out int decH)
    {
        decW = 0;
        decH = 0;

        if (_lastDecodedW > 0 && _lastDecodedH > 0 &&
            (_decode.Data == null || _decode.Width != _lastDecodedW || _decode.Height != _lastDecodedH ||
             _decode.Data.Length < (long)_lastDecodedW * _lastDecodedH * 4))
        {
            _decode = new FrameBuffer
            {
                Data = new byte[_lastDecodedW * _lastDecodedH * 4],
                Width = _lastDecodedW,
                Height = _lastDecodedH
            };
        }

        int rc;
        fixed (byte* pIn = packet.Data)
        fixed (byte* pOut = _decode.Data)
        {
            rc = OpenUUNativeMethods.openuu_decoder_decode_annexb(
                decoder,
                pIn,
                packet.Data.Length,
                packet.TimestampUs,
                _decode.Data is { Length: > 0 } ? pOut : null,
                _decode.Width * 4,
                _decode.Data?.Length ?? 0,
                out decW,
                out decH
            );
        }

        bool geometryMismatch = _decode.Data == null ||
                                _decode.Width != decW ||
                                _decode.Height != decH ||
                                _decode.Data.Length < (long)decW * decH * 4;
        if ((rc == 1 || rc == 2) && decW > 0 && decH > 0 && (rc == 2 || geometryMismatch))
        {
            _decode = new FrameBuffer
            {
                Data = new byte[decW * decH * 4],
                Width = decW,
                Height = decH
            };
            fixed (byte* pOut2 = _decode.Data)
            {
                rc = OpenUUNativeMethods.openuu_decoder_copy_last_bgra(
                    decoder,
                    pOut2,
                    decW * 4,
                    _decode.Data.Length
                );
            }
        }

        if (rc == 1 && decW > 0 && decH > 0)
        {
            _lastDecodedW = decW;
            _lastDecodedH = decH;
            lock (_stagingLock)
            {
                (_published, _decode) = (_decode, _published);
                _publishedAt = Stopwatch.GetTimestamp();
            }
        }

        return rc;
    }
}
