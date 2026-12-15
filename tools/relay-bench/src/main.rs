//! Synthetic, single-window relay benchmark. Usage from the repository root
//!
//! cargo run --manifest-path tools/relay-bench/Cargo.toml -- 2000 16 72
//! cargo run --release --manifest-path tools/relay-bench/Cargo.toml -- 5000 16 269 5000 retina
//!
//! Arguments are upload kbit/s per peer, duration in seconds and added round-trip
//! delay in ms. Optionally set the middle-third bandwidth (kbit/s), then
//! "adaptive" (Auto, default), "original" (Original), "desktop" (low-motion
//! 1080p Original), "retina" (low-motion 1440p Original), or "legacy" for
//! the previous hint-only encoder. The optional sixth argument is the size
//! of a 1080p keyframe in KiB, scaled by the encoded pixel count.
//! Localhost only. No codec, renderer, Internet lookup or direct IP path.
//! Latency runs from submission through receipt on video_rx, including all queues.
//! A three-second drain follows the requested duration. Missing frames include
//! submission failures, superseded frames and frames still in flight at shutdown.
use iroh::{endpoint::presets, Endpoint, RelayConfig, RelayMap, RelayMode, RelayUrl};
use iroh_relay::server::{ClientRateLimit, RelayConfig as ServerRelay, Server, ServerConfig};
use openuu_core::{
    identity::DeviceIdentity,
    protocol::{pb, VideoCodec, VideoFrame, VIDEO_FLAG_KEYFRAME},
    transport::{accept_iroh_session, connect_via_iroh, init_crypto, RelayBudget, RELAY_POLL_MS},
    wan::{wan_quic_config, LinkMode, PinRateLimiter, ALPN_OPENUU},
};
use std::{
    net::SocketAddr,
    num::NonZeroU32,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
    sync::mpsc,
};

async fn route(
    mut read: tokio::net::tcp::OwnedReadHalf,
    mut write: tokio::net::tcp::OwnedWriteHalf,
    kbps: Arc<AtomicU64>,
    delay_ms: u64,
) {
    let (tx, mut rx) = mpsc::channel::<(Instant, Vec<u8>)>(64);
    // Charge serialization time per byte, while propagation delays overlap.
    let queue = async move {
        let mut ready = Instant::now();
        let mut buf = [0u8; 4096];
        while let Ok(n) = read.read(&mut buf).await {
            if n == 0 {
                break;
            }
            ready = ready.max(Instant::now())
                + Duration::from_nanos(n as u64 * 8_000_000 / kbps.load(Ordering::Relaxed));
            if tx
                .send((ready + Duration::from_millis(delay_ms), buf[..n].to_vec()))
                .await
                .is_err()
            {
                break;
            }
        }
    };
    let forward = async move {
        while let Some((when, buf)) = rx.recv().await {
            if Instant::now() < when {
                tokio::time::sleep_until(when.into()).await
            }
            if write.write_all(&buf).await.is_err() {
                break;
            }
        }
    };
    tokio::join!(queue, forward);
}

async fn proxy(addr: SocketAddr, kbps: Arc<AtomicU64>, rtt_ms: u64) -> RelayUrl {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    tokio::spawn(async move {
        while let Ok((from, _)) = listener.accept().await {
            let kbps = kbps.clone();
            tokio::spawn(async move {
                let to = TcpStream::connect(addr).await.unwrap();
                from.set_nodelay(true).unwrap();
                to.set_nodelay(true).unwrap();
                let (cr, cw) = from.into_split();
                let (sr, sw) = to.into_split();
                // One bottleneck per direction (upload toward the relay), symmetric RTT across 4 TCP legs.
                tokio::select! {
                    _ = route(cr, sw, kbps, rtt_ms / 4) => {},
                    _ = route(sr, cw, Arc::new(AtomicU64::new(1_000_000)), rtt_ms / 4) => {},
                }
            });
        }
    });
    url
}

async fn endpoint(id: &DeviceIdentity, url: RelayUrl) -> Endpoint {
    // Prohibit a direct upgrade between the two hosts on the same machine.
    Endpoint::builder(presets::Minimal)
        .clear_address_lookup()
        .clear_ip_transports()
        .secret_key(id.iroh_secret.clone())
        .alpns(vec![ALPN_OPENUU.to_vec()])
        .transport_config(wan_quic_config().unwrap())
        .relay_mode(RelayMode::Custom(RelayMap::from_iter([RelayConfig::new(
            url, None,
        )])))
        .bind()
        .await
        .unwrap()
}

fn percentile(sorted: &[u64], p: usize) -> u64 {
    sorted[((sorted.len() - 1) * p + 50) / 100]
}

fn input(index: usize, default: u64, range: std::ops::RangeInclusive<u64>) -> u64 {
    let n = std::env::args()
        .nth(index)
        .map(|s| s.parse().expect("expected unsigned integer"))
        .unwrap_or(default);
    assert!(range.contains(&n), "argument {index} outside {range:?}");
    n
}

async fn run(rt: &Runtime) {
    let kbps = input(1, 2000, 100..=1_000_000);
    let seconds = input(2, 16, 1..=3600);
    let rtt = input(3, 72, 0..=1000);
    let middle = input(4, kbps, 100..=1_000_000);
    let mode = std::env::args().nth(5).unwrap_or_else(|| "adaptive".into());
    let desktop = matches!(mode.as_str(), "desktop" | "retina");
    let original = desktop || mode == "original";
    assert!(original || matches!(mode.as_str(), "adaptive" | "legacy"));
    let adaptive = mode != "legacy";
    // A 1920x1080 pt desktop at 2x reaches Original's 2560-pixel limit.
    // Let the host set the ramp even when deltas use very little bandwidth.
    let (source_edge, source_bps) = if mode == "retina" {
        (2560, 4_900_000)
    } else {
        (1920, 4_354_560)
    };
    let keyframe_kib = input(6, 72, 1..=1024);
    let limit = Arc::new(AtomicU64::new(kbps));
    // Match the tunnel deployment token bucket independently of the simulated access link.
    init_crypto();
    let mut sc = ServerConfig::default();
    let mut cfg = ServerRelay::new(([127, 0, 0, 1], 0));
    let mut lim = ClientRateLimit::new(NonZeroU32::new(1_310_720).unwrap());
    lim.max_burst_bytes = NonZeroU32::new(2_097_152);
    cfg.limits.client_rx = Some(lim);
    sc.relay = Some(cfg);
    let server = Server::spawn(sc).await.unwrap();
    let url = proxy(server.http_addr().unwrap(), limit.clone(), rtt).await;
    let host_id = DeviceIdentity::ephemeral("synthetic-host").unwrap();
    let client_id = DeviceIdentity::ephemeral("synthetic-client").unwrap();
    let (a, b) = tokio::join!(
        endpoint(&host_id, url.clone()),
        endpoint(&client_id, url.clone())
    );
    tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(a.online(), b.online())
    })
    .await
    .expect("online");
    let lim = PinRateLimiter::default();
    let (host, client) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(
            accept_iroh_session(&a, &host_id, Some("123456"), &lim),
            connect_via_iroh(&b, &client_id, a.addr(), "123456")
        )
    })
    .await
    .expect("handshake");
    let (host, mut hch, ..) = host.unwrap();
    let (client, mut ch, ..) = client.unwrap();
    eprintln!("relay={} initial={:?}", url, host.link_telemetry());
    assert_eq!(host.link_telemetry().mode, LinkMode::WanRelay);
    if original {
        // The FFI emits an initial budget before receiving the viewer's preset.
        host.relay_budget();
        let quality = pb::ControlEnvelope {
            seq: 1,
            payload: Some(pb::control_envelope::Payload::StreamQuality(
                pb::StreamQualityRequest {
                    quality_mode: 1,
                    prefer_hevc: true,
                    ..Default::default()
                },
            )),
        };
        client.send_control(&quality).await.unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), hch.control_rx.recv())
            .await
            .expect("quality handshake");
        assert_eq!(received, Some(quality));
    }
    let start = Instant::now();
    // Only the proxy gets the schedule. Neither endpoint knows the limit.
    tokio::spawn(async move {
        let third = Duration::from_secs(seconds) / 3;
        tokio::time::sleep_until((start + third).into()).await;
        limit.store(middle, Ordering::Relaxed);
        tokio::time::sleep_until((start + third * 2).into()).await;
        limit.store(kbps, Ordering::Relaxed);
    });
    let recv = tokio::spawn(async move {
        let mut records = Vec::new();
        while let Some(f) = ch.video_rx.recv().await {
            let at = start.elapsed().as_micros() as u64;
            let id = u32::from_le_bytes(f.payload[0..4].try_into().unwrap());
            records.push((at, f.timestamp_us, id, f.is_keyframe()));
        }
        records
    });
    // Legacy uses the original slow-start/backoff model. Adaptive modes poll
    // the real host controller and charge an IDR only for actual size changes.
    // The first hint requests an IDR immediately, later ones share a 3s cooldown.
    let mut seq = 0u32;
    let mut rejected = 0;
    let mut generated_idrs = 0;
    let mut level: usize = 0;
    let mut next = Instant::now();
    let mut last_idr_ms: Option<u64> = None;
    let mut request = Some(0);
    let mut hints = 0;
    let mut last_decay_ms = 0u64;
    let mut budget = RelayBudget::default();
    let mut next_poll_ms = 0;
    let mut payload_bytes = 0u64;
    let mut last_format = (0, 0, 0);
    while start.elapsed() < Duration::from_secs(seconds) {
        // Mirror the FFI consumer: only the actual transport hint lowers quality.
        tokio::select! {
            biased;
            window = host.congestion_hint() => {
                assert_eq!(window, 1);
                let now = start.elapsed().as_millis() as u64;
                hints += 1;
                last_decay_ms = now;
                if !adaptive { level = (level + 1).min(3); }
                let due = request.unwrap_or_else(|| last_idr_ms.map_or(now, |t| now.max(t + 3000)));
                request = Some(due);
                last_idr_ms = Some(due);
                eprintln!("hint seq={seq} at={now} level={level} idr_due={due} rtt={}", host.link_telemetry().rtt_ms);
                continue;
            }
            _ = tokio::time::sleep_until(next.into()) => {}
        }
        let now = start.elapsed().as_millis() as u64;
        if now >= seconds * 1000 {
            break;
        }
        let tel = host.link_telemetry();
        assert_eq!(tel.mode, LinkMode::WanRelay);
        if level > 0 && now >= last_decay_ms + 10_000 {
            level -= 1;
            last_decay_ms = now
        }
        if adaptive && now >= next_poll_ms {
            let new = host.relay_budget();
            assert!(new.max_fps > 0);
            if new.max_long_edge.min(source_edge) != budget.max_long_edge.min(source_edge) {
                request = Some(now);
            }
            if new != budget || next_poll_ms % 1000 == 0 {
                eprintln!(
                    "budget at={now} estimate={} rtt={} {new:?}",
                    host.relay_estimated_kbps(),
                    tel.rtt_ms
                );
            }
            budget = new;
            next_poll_ms += RELAY_POLL_MS;
        }
        let fps = if desktop {
            u64::from(budget.max_fps).min(6)
        } else if adaptive {
            u64::from(budget.max_fps).min(30)
        } else {
            [30, 22, 18, 18][level]
        };
        let bps = [4_354_560, 2_358_720, 1_122_509, 812_851][level].min(if now < 1500 {
            2_000_000
        } else {
            9_500_000
        });
        let (edge, bps) = if adaptive {
            (
                u64::from(budget.max_long_edge.min(source_edge)),
                (u64::from(budget.max_bitrate_kbps) * 1000).min(source_bps),
            )
        } else {
            ([1920, 1600, 1280, 1280][level], bps)
        };
        last_format = (edge, fps, bps);
        let is_key = request.is_some_and(|t| t <= now);
        let size = if is_key {
            request = None;
            generated_idrs += 1;
            if adaptive {
                keyframe_kib * 1024 * edge * edge / (1920 * 1920)
            } else {
                keyframe_kib * 1024 * [100, 72, 48, 48][level] / 100
            }
        } else if desktop {
            // ~30 kbps at 6 fps, below the minimum packet train sample size.
            625
        } else {
            bps / 8 / fps
        };
        payload_bytes += size;
        let mut data = vec![0x40; size as usize];
        data[0..4].copy_from_slice(&seq.to_le_bytes());
        let frame = VideoFrame {
            codec: VideoCodec::Hevc,
            flags: if is_key { VIDEO_FLAG_KEYFRAME } else { 0 },
            window_id: 1,
            timestamp_us: start.elapsed().as_micros() as u64,
            width: edge as u16,
            height: (edge * 9 / 16) as u16,
            payload: data.into(),
        };
        let code = host.submit_video_frame_realtime(rt, &frame);
        if code != 0 {
            rejected += 1;
        }
        if is_key {
            eprintln!("keyframe seq={} at={} size={} rc={}", seq, now, size, code)
        }
        seq += 1;
        next += Duration::from_nanos(1_000_000_000 / fps);
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(a.metrics().socket.send_relay.get() > 0);
    let limited = a.metrics().socket.relay_conns_ratelimited.get();
    host.close();
    client.close();
    let records = tokio::time::timeout(Duration::from_secs(2), recv)
        .await
        .unwrap()
        .unwrap();

    assert!(records.len() >= 2, "insufficient relay data");
    let mut delays = Vec::new();
    let mut gaps = Vec::new();
    let mut last_id = None;
    let mut prev = records[0].0;
    let mut keys = 0;
    let mut broken_chains = 0;
    for &(at, sent, id, key) in &records {
        if key {
            keys += 1;
        } else if last_id.is_none_or(|n| id != n + 1) {
            broken_chains += 1;
        }
        if last_id.is_some() {
            gaps.push((at - prev) / 1000);
        }
        delays.push((at - sent) / 1000);
        prev = at;
        last_id = Some(id);
    }
    delays.sort_unstable();
    gaps.sort_unstable();
    let first = records[0].0 / 1000;
    let received = records.len();
    let missing = seq as usize - received;
    let (edge, fps, bps) = last_format;
    let tail_ms = (seconds * 1000).saturating_sub(prev / 1000);
    let on_time = records.iter().filter(|r| r.0 < seconds * 1_000_000).count();
    println!(
        "received_fps={:.2} tail_ms={tail_ms}",
        on_time as f64 / seconds as f64
    );
    println!("mode={mode} middle_kbps={middle} final_edge={edge} final_fps={fps} final_bps={bps} offered_video_kbps={} delay_p99_ms={}", payload_bytes * 8 / seconds / 1000, percentile(&delays, 99));
    println!("upload_kbps={kbps} duration_s={seconds} added_rtt_ms={rtt} first_frame_ms={first} rate_limit_events={limited}");
    println!("submitted={seq} rejected={rejected} received={received} missing={missing} hints={hints} idr_submitted={generated_idrs} idr_received={keys} broken_chains={broken_chains}");
    println!("delay_p50_ms={} delay_p95_ms={} delay_max_ms={} gap_p95_ms={} gap_max_ms={} gaps_over_250ms={}",
        percentile(&delays, 50), percentile(&delays, 95), percentile(&delays, 100),
        percentile(&gaps, 95), percentile(&gaps, 100), gaps.iter().filter(|&&t| t > 250).count());
    tokio::join!(a.close(), b.close());
    server.shutdown().await.unwrap();
    assert_eq!(
        broken_chains, 0,
        "received a P-frame without its immediate reference"
    );
}
fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(run(&rt));
}
