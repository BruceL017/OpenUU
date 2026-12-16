//! Per-socket races for native and WebRTC hosts. Never reuse an IP:port
//! measured on another socket, or assume the previous network is still fast.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep_until, timeout, Instant};

use super::{addr_priority, build_stun_binding_request, parse_stun_binding_response, STUN_SERVERS};

const DNS_LIMIT: Duration = Duration::from_millis(320);
const SINGLE_RETRY: Duration = Duration::from_millis(200);
const REPLY_LIMIT: Duration = Duration::from_millis(580);
pub(super) const RACE_LIMIT: Duration = DNS_LIMIT.saturating_add(REPLY_LIMIT);
pub(super) const DIAL_GRACE: Duration = Duration::from_millis(95);
const SPLIT_EXIT_GRACE: Duration = Duration::from_millis(260);

pub(crate) struct Datagram {
    pub destination: SocketAddr,
    pub source: SocketAddr,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct Sample {
    pub addr: SocketAddr,
    server: String,
    // A router allocates ports in request order, independent of network latency.
    sequence: usize,
}

#[derive(Default)]
pub(super) struct ProbeResult {
    pub queried: usize,
    pub samples: Vec<Sample>,
}

// Only infer an increment from consecutive sends. A missing server between
// two responses can otherwise double the apparent allocation step.
pub(super) fn predict_adjacent_port(a: &Sample, b: &Sample) -> Option<SocketAddr> {
    if a.addr.ip() != b.addr.ip() || a.sequence.abs_diff(b.sequence) != 1 {
        return None;
    }
    let (first, last) = if a.sequence < b.sequence {
        (a.addr, b.addr)
    } else {
        (b.addr, a.addr)
    };
    let step = i32::from(last.port()) - i32::from(first.port());
    let next = i32::from(last.port()) + step;
    ((1..=2).contains(&step.abs()) && (1024..=65534).contains(&next))
        .then(|| SocketAddr::new(last.ip(), next as u16))
}

// Shared only across the adapters in one attempt. No DNS or mapping cache
// survives a network change or a reconnect.
pub(super) type PhysicalDns = Arc<tokio::sync::OnceCell<Option<SocketAddr>>>;

pub(super) async fn probe(
    socket: &UdpSocket,
    second_reply_grace: Duration,
    physical_dns: Option<PhysicalDns>,
) -> ProbeResult {
    collect(
        socket,
        resolve_servers(STUN_SERVERS, physical_dns),
        second_reply_grace,
        None,
        RACE_LIMIT,
    )
    .await
}

pub(crate) async fn first_for_ice(
    socket: &UdpSocket,
    replies: Option<mpsc::Receiver<Datagram>>,
    servers: &[&str],
) -> Option<SocketAddr> {
    // Trickle runs in the background. Older browsers need the SDP answer
    // within the original 420ms budget even if all services are unreachable.
    let limit = if replies.is_some() {
        RACE_LIMIT
    } else {
        Duration::from_millis(420)
    };
    let result = collect(socket, resolve_all(servers), Duration::ZERO, replies, limit).await;
    result.samples.first().map(|s| s.addr)
}

type Lookups = JoinSet<Option<(String, SocketAddr)>>;
fn resolve_all(servers: &[&str]) -> Lookups {
    resolve_servers(servers, None)
}

fn resolve_servers(servers: &[&str], physical_dns: Option<PhysicalDns>) -> Lookups {
    let mut lookups = JoinSet::new();
    for &server in servers {
        let name = server.to_owned();
        let dns = physical_dns.clone();
        lookups.spawn(async move {
            let addrs = timeout(DNS_LIMIT, tokio::net::lookup_host(name.as_str()))
                .await
                .ok()?
                .ok()?;
            let addr = select_destination(&name, addrs, dns).await?;
            Some((name, addr))
        });
    }
    lookups
}

// A UDP response via a Fake-IP proxy can be a valid STUN packet but says
// nothing about the physical interface. Keep the OS path and WebRTC intact.
async fn select_destination(
    server: &str,
    mut addrs: impl Iterator<Item = SocketAddr>,
    dns: Option<PhysicalDns>,
) -> Option<SocketAddr> {
    let Some(dns) = dns else {
        return addrs.find(SocketAddr::is_ipv4);
    };
    let mut fake = false;
    for addr in addrs {
        if let SocketAddr::V4(v4) = addr {
            if addr_priority(addr.ip()) == 1 {
                return Some(addr);
            }
            fake |= matches!(v4.ip().octets(), [198, 18 | 19, _, _]);
        }
    }
    // Ask Cloudflare only for its own public STUN name. Never disclose a
    // custom host, peer, or third-party provider to an extra resolver.
    if fake && server == "stun.cloudflare.com:3478" && STUN_SERVERS.contains(&server) {
        return *dns.get_or_init(cloudflare_stun_address).await;
    }
    None
}

const CF_STUN_DOH_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

async fn cloudflare_stun_address() -> Option<SocketAddr> {
    static DOH_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    static DOH_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(SocketAddr, std::time::Instant)>>> =
        std::sync::OnceLock::new();

    let cache = DOH_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((addr, fetched_at)) = *guard {
            if fetched_at.elapsed() < CF_STUN_DOH_CACHE_TTL {
                return Some(addr);
            }
        }
    }

    let client = match DOH_CLIENT.get() {
        Some(c) => c.clone(),
        None => {
            let built = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_millis(450))
                .pool_idle_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(1)
                .build()
                .ok()?;
            let _ = DOH_CLIENT.set(built.clone());
            built
        }
    };

    let reply = client
        .get("https://cloudflare-dns.com/dns-query?name=stun.cloudflare.com&type=A")
        .header(reqwest::header::ACCEPT, "application/dns-json")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json::<serde_json::Value>()
        .await
        .ok()?;
    let resolved = cloudflare_a_record(&reply)?;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((resolved, std::time::Instant::now()));
    }
    Some(resolved)
}

fn cloudflare_a_record(reply: &serde_json::Value) -> Option<SocketAddr> {
    if reply["Status"] != 0 || reply["TC"] == true {
        return None;
    }
    reply["Answer"].as_array()?.iter().find_map(|a| {
        if a["type"] != 1
            || !a["name"]
                .as_str()?
                .trim_end_matches('.')
                .eq_ignore_ascii_case("stun.cloudflare.com")
        {
            return None;
        }
        let ip = a["data"].as_str()?.parse::<std::net::Ipv4Addr>().ok()?;
        let addr = SocketAddr::from((ip, 3478));
        (addr_priority(addr.ip()) == 1).then_some(addr)
    })
}

struct Request {
    name: String,
    to: SocketAddr,
    tx_id: [u8; 12],
    answered: bool,
}

// A split-tunnel router can send one STUN destination through a different
// public exit. Keep the fastest reply for normal NAT (including changing
// ports on the same IP). On conflicting IPs use the remaining race time
// to check for an exact match from an independent destination.
fn have_mapping(samples: &mut [Sample]) -> bool {
    if samples.len() < 2 {
        return false;
    }
    if samples[0].addr.ip() == samples[1].addr.ip() {
        return true;
    }
    let last = samples.len() - 1;
    if let Some(other) = samples[..last]
        .iter()
        .position(|s| s.addr == samples[last].addr)
    {
        samples.swap(0, other);
        samples.swap(1, last);
        return true;
    }
    false
}

fn accept_reply(requests: &mut [Request], source: SocketAddr, bytes: &[u8]) -> Option<Sample> {
    let (sequence, req) = requests
        .iter_mut()
        .enumerate()
        .find(|(_, req)| req.to == source && !req.answered)?;
    let addr = parse_stun_binding_response(bytes, &req.tx_id)?;
    // Accept public IPv4 bindings only. A CGNAT, Fake-IP or LAN address
    // returned by a proxy cannot win a public mapping race.
    if !addr.is_ipv4() || addr.port() == 0 || addr_priority(addr.ip()) != 1 {
        return None;
    }
    req.answered = true;
    Some(Sample {
        addr,
        sequence,
        server: std::mem::take(&mut req.name),
    })
}

// A Trickle ICE session already has a UDP reader, so it forwards responses
// to this channel. Reading the socket twice would steal ICE connectivity checks.
async fn receive(
    socket: &UdpSocket,
    replies: &mut Option<mpsc::Receiver<Datagram>>,
    buf: &mut [u8],
) -> Option<(usize, SocketAddr)> {
    if let Some(rx) = replies {
        let local = socket.local_addr().ok()?;
        while let Some(packet) = rx.recv().await {
            let n = packet.data.len();
            if packet.destination == local && n <= buf.len() {
                buf[..n].copy_from_slice(&packet.data);
                return Some((n, packet.source));
            }
        }
        return None;
    }
    loop {
        match socket.recv_from(buf).await {
            Ok(packet) => return Some(packet),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                continue
            }
            Err(_) => return None,
        }
    }
}

// Only conflicting public IPs get past have_mapping with two or more
// replies. Allow time for an independent confirmation without moving the
// start of the window forward on every reply or extending the race itself.
fn reply_deadline(
    hard_deadline: Instant,
    first_reply_at: Instant,
    reply_count: usize,
    second_reply_grace: Duration,
) -> Instant {
    let grace = match reply_count {
        0 => return hard_deadline,
        1 => second_reply_grace,
        _ => SPLIT_EXIT_GRACE,
    };
    hard_deadline.min(first_reply_at + grace)
}

async fn collect(
    socket: &UdpSocket,
    mut lookups: Lookups,
    second_reply_grace: Duration,
    mut replies: Option<mpsc::Receiver<Datagram>>,
    limit: Duration,
) -> ProbeResult {
    let single_server = lookups.len() == 1;
    let mut retransmit_at = None;
    let mut requests: Vec<Request> = Vec::with_capacity(lookups.len());
    let mut samples = Vec::with_capacity(2);
    let start = Instant::now();
    let mut hard_deadline = start + limit;
    let mut first_reply_at = start;
    let mut buf = [0u8; 2048];
    while !lookups.is_empty() || samples.len() < requests.len() {
        let deadline = reply_deadline(
            hard_deadline,
            first_reply_at,
            samples.len(),
            second_reply_grace,
        );
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => break,
            packet = receive(socket, &mut replies, &mut buf), if samples.len() < requests.len() => {
                let Some((n, from)) = packet else { break };
                let Some(sample) = accept_reply(&mut requests, from, &buf[..n]) else { continue };
                if samples.is_empty() {
                    first_reply_at = Instant::now();
                    tracing::debug!(server = %sample.server,
                        elapsed_ms = start.elapsed().as_millis() as u64, "first valid STUN reply");
                }
                samples.push(sample);
                if second_reply_grace.is_zero() || have_mapping(&mut samples) { break; }
            }
            // A single lost datagram must not eliminate the only provider.
            // Retry the same transaction once, inside the original deadline.
            _ = sleep_until(retransmit_at.unwrap_or(deadline)), if retransmit_at.is_some() => {
                retransmit_at = None;
                if let Some(req) = requests.first().filter(|r| !r.answered) {
                    let packet = build_stun_binding_request(&req.tx_id);
                    let _ = socket.send_to(&packet, req.to).await;
                }
            }
            result = lookups.join_next(), if !lookups.is_empty() => {
                if lookups.is_empty() {
                    hard_deadline = hard_deadline.min(Instant::now() + REPLY_LIMIT);
                }
                let Some(Ok(Some((name, to)))) = result else { continue };
                if requests.iter().any(|r| r.to.ip() == to.ip()) {
                    continue;
                }
                let mut tx_id = [0; 12];
                rand::thread_rng().fill_bytes(&mut tx_id);
                let packet = build_stun_binding_request(&tx_id);
                if socket.send_to(&packet, to).await.is_ok() {
                    requests.push(Request { name, to, tx_id, answered: false });
                    if single_server {
                        retransmit_at = Some(Instant::now() + SINGLE_RETRY);
                    }
                }
            }
        }
    }
    ProbeResult {
        queried: requests.len(),
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_build_mode_is_explicit_and_shared() {
        let own = "openuu-relay.1kb.ren:3478";
        if option_env!("OPENUU_STUN_MODE") == Some("self-hosted") {
            assert_eq!(STUN_SERVERS, &[own]);
        } else {
            assert!(STUN_SERVERS.contains(&own));
            assert!(STUN_SERVERS.len() > 1);
        }
    }

    #[tokio::test]
    async fn physical_stun_rejects_proxy_destinations_and_respects_isolated_mode() {
        let fake = "198.19.1.7:3478".parse::<SocketAddr>().unwrap();
        let real = "113.88.70.225:3478".parse::<SocketAddr>().unwrap();
        let provider = "stun.cloudflare.com:3478";
        let cache = PhysicalDns::default();
        cache.set(Some(real)).unwrap();
        let dns = || Some(cache.clone());
        let fake_dns = || std::iter::once(fake);
        assert_eq!(
            select_destination(provider, fake_dns(), None).await,
            Some(fake)
        );
        assert_eq!(
            select_destination("openuu-relay.1kb.ren:3478", fake_dns(), dns()).await,
            None
        );
        assert_eq!(
            select_destination(provider, [fake, real].into_iter(), dns()).await,
            Some(real)
        );
        assert_eq!(
            select_destination(provider, fake_dns(), dns()).await,
            STUN_SERVERS.contains(&provider).then_some(real)
        );
        let local = "127.0.0.1:3478".parse::<SocketAddr>().unwrap();
        assert_eq!(
            select_destination(provider, std::iter::once(local), dns()).await,
            None
        );
    }

    #[test]
    fn fallback_accepts_only_public_records_for_the_expected_stun_name() {
        let mut answer = serde_json::json!({"Status": 0, "Answer": [
            {"type": 1, "name": "another.example", "data": "113.88.70.222"},
            {"type": 1, "name": "stun.cloudflare.com", "data": "198.18.0.1"},
            {"type": 1, "name": "stun.cloudflare.com", "data": "10.1.1.2"},
            {"type": 5, "name": "stun.cloudflare.com", "data": "113.88.70.223"}
        ]});
        assert_eq!(cloudflare_a_record(&answer), None);
        answer["Answer"][3]["type"] = 1.into();
        assert_eq!(
            cloudflare_a_record(&answer),
            Some("113.88.70.223:3478".parse().unwrap())
        );
        answer["Status"] = 2.into();
        assert_eq!(cloudflare_a_record(&answer), None);
    }

    #[tokio::test]
    async fn a_single_provider_retries_one_lost_request_without_inventing_a_second_mapping() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut lookups = JoinSet::new();
        lookups.spawn(async move { Some(("local".into(), addr)) });
        let respond = async {
            let mut first = [0; 20];
            let mut second = [0; 20];
            let (_, from) = server.recv_from(&mut first).await.unwrap();
            let (_, again) = server.recv_from(&mut second).await.unwrap();
            assert_eq!(from, again);
            assert_eq!(first, second);
            server.send_to(&reply(&second, 9000), again).await.unwrap();
        };
        let race = collect(&socket, lookups, DIAL_GRACE, None, RACE_LIMIT);
        let (result, _) = timeout(Duration::from_secs(2), async {
            tokio::join!(race, respond)
        })
        .await
        .unwrap();
        assert_eq!(result.queried, 1);
        assert_eq!(result.samples.len(), 1);
        assert_eq!(
            super::super::stun_outcome(0, 51000, result).nat_type_code(),
            "unknown"
        );
    }

    #[test]
    fn only_conflicting_replies_extend_the_window_within_the_hard_limit() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let first = start + ms(40);
        let hard = start + REPLY_LIMIT;
        let until = |count| reply_deadline(hard, first, count, DIAL_GRACE);
        assert_eq!(until(0), hard);
        assert_eq!(until(1), start + ms(135));
        // A different exit at 90 ms allows a confirming reply at 210 ms.
        // Additional conflicting samples cannot keep restarting this timer.
        assert_eq!(until(2), start + ms(300));
        assert_eq!(until(3), until(2));
        let short = start + ms(180);
        assert_eq!(reply_deadline(short, first, 2, DIAL_GRACE), short);
        assert_eq!(reply_deadline(hard, first, 1, ms(220)), first + ms(220));
    }

    #[test]
    fn split_exit_prefers_an_exact_pair_but_port_changes_keep_send_order() {
        let sample = |addr: &str, sequence| Sample {
            addr: addr.parse().unwrap(),
            sequence,
            server: format!("server-{sequence}"),
        };
        let mut split = vec![sample("203.0.113.1:1234", 0), sample("203.0.113.2:3456", 1)];
        assert!(!have_mapping(&mut split));
        split.push(sample("203.0.113.2:9797", 2));
        assert!(!have_mapping(&mut split));
        split.push(sample("203.0.113.2:3456", 3));
        assert!(have_mapping(&mut split));
        assert_eq!(split[0].sequence, 1);
        assert_eq!(split[0].addr, split[1].addr);
        let outcome = super::super::stun_outcome(
            39482,
            39482,
            ProbeResult {
                queried: 4,
                samples: split,
            },
        );
        assert_eq!(outcome.servers_responded, 4);
        assert!(!outcome.symmetric_nat);
        assert_eq!(
            outcome.external_addrs,
            vec![
                "203.0.113.2:3456".parse::<SocketAddr>().unwrap(),
                "203.0.113.1:1234".parse().unwrap()
            ]
        );
        let mut symmetric = [sample("203.0.113.3:1235", 1), sample("203.0.113.3:1234", 0)];
        assert!(have_mapping(&mut symmetric));
        assert_eq!(symmetric[0].sequence, 1);
    }

    // Run explicitly on each affected network. Never print the public mapping.
    #[tokio::test]
    #[ignore = "sends UDP Binding requests to the configured public STUN services"]
    async fn public_stun_health() {
        let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let mut usable = 0;
        for &server in STUN_SERVERS {
            let start = Instant::now();
            let result = collect(
                &socket,
                resolve_all(&[server]),
                Duration::ZERO,
                None,
                RACE_LIMIT,
            )
            .await;
            let state = if result.queried == 0 {
                "DNS or send failed"
            } else if result.samples.is_empty() {
                "no valid UDP response"
            } else {
                usable += 1;
                "Binding OK"
            };
            eprintln!("{server}  {state}  {} ms", start.elapsed().as_millis());
        }
        let start = Instant::now();
        let race = probe(&socket, Duration::ZERO, None).await;
        let best = race
            .samples
            .first()
            .expect("all configured STUN servers failed");
        eprintln!(
            "Fastest valid binding: {} ({} ms)",
            best.server,
            start.elapsed().as_millis()
        );
        let start = Instant::now();
        let classification = crate::wan::diagnose_nat_type(&Default::default(), None).await;
        eprintln!(
            "Link Check: {classification} ({} ms)",
            start.elapsed().as_millis()
        );
        assert!(usable > 0, "no usable public STUN server on this network");
    }

    fn reply(req: &[u8; 20], port: u16) -> Vec<u8> {
        let mut msg = vec![1, 1, 0, 12];
        msg.extend_from_slice(&req[4..]);
        msg.extend_from_slice(&[0, 1, 0, 8, 0, 1]);
        msg.extend_from_slice(&port.to_be_bytes());
        msg.extend_from_slice(&[113, 88, 70, 225]);
        msg
    }

    async fn verify_probe_handoff(ip: std::net::Ipv4Addr) {
        use crate::wan::{bind_probe, init_crypto, stun_outcome, try_probed_binding};
        use iroh::{endpoint::presets, endpoint::PortmapperConfig, Endpoint, RelayMode};
        init_crypto();
        let builder = || {
            Endpoint::builder(presets::Minimal)
                .clear_address_lookup()
                .alpns(vec![crate::wan::ALPN_OPENUU.to_vec()])
                .relay_mode(RelayMode::Disabled)
                .portmapper_config(PortmapperConfig::Disabled)
        };
        let server = UdpSocket::bind((ip, 0)).await.unwrap();
        let addr = server.local_addr().unwrap();
        // The requested port is busy. The replacement must stay on the same source.
        let socket = bind_probe(ip, addr.port()).await.unwrap();
        let local = socket.local_addr().unwrap();
        assert_ne!(local.port(), addr.port());
        assert_eq!(local.ip(), ip);
        let mut lookups = Lookups::new();
        lookups.spawn(async move { Some(("local".into(), addr)) });
        let respond = async {
            let mut req = [0; 20];
            let (_, from) = server.recv_from(&mut req).await.unwrap();
            assert_eq!(from, local);
            server.send_to(&reply(&req, 49000), from).await.unwrap();
        };
        let probe = collect(&socket, lookups, DIAL_GRACE, None, RACE_LIMIT);
        let (result, _) = timeout(Duration::from_secs(2), async {
            tokio::join!(probe, respond)
        })
        .await
        .unwrap();
        let stun = stun_outcome(addr.port(), local.port(), result);
        assert_eq!(stun.servers_responded, 1);
        assert!(try_probed_binding(builder(), ip, &stun).await.is_none());
        drop(socket);
        let ep = try_probed_binding(builder(), ip, &stun).await.unwrap();
        let bound = ep
            .bound_sockets()
            .into_iter()
            .filter(SocketAddr::is_ipv4)
            .collect::<Vec<_>>();
        assert_eq!(bound, [local]);
        assert!(ep.addr().ip_addrs().any(|a| *a == stun.external_addrs[0]));
        // Remove the synthetic external hint before pairing. Both endpoints
        // communicate only on this machine, without a relay or a public peer.
        assert!(ep.remove_external_addr(&stun.external_addrs[0]).await);
        let other = builder()
            .clear_ip_transports()
            .bind_addr(SocketAddr::from((ip, 0)))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let target = iroh::EndpointAddr::new(ep.id()).with_ip_addr(local);
        timeout(Duration::from_secs(5), async {
            let (client, host) =
                tokio::join!(other.connect(target, crate::wan::ALPN_OPENUU), async {
                    ep.accept().await.unwrap().await.unwrap()
                });
            let client = client.unwrap();
            assert_eq!(host.remote_id(), other.id());
            let mut send = client.open_uni().await.unwrap();
            send.write_all(b"direct").await.unwrap();
            send.finish().unwrap();
            let mut recv = host.accept_uni().await.unwrap();
            assert_eq!(recv.read_to_end(16).await.unwrap(), b"direct");
            assert!(client.paths().iter().any(|p| p.is_selected() && p.is_ip()));
        })
        .await
        .expect("direct QUIC exchange after handing off the STUN port");
        other.close().await;
        ep.close().await;
    }

    #[tokio::test]
    async fn local_probe_handoff_requires_the_same_address_and_port() {
        verify_probe_handoff(std::net::Ipv4Addr::LOCALHOST).await;
    }

    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    #[ignore = "requires an active physical IPv4 adapter, talks only to the same computer"]
    async fn desktop_adapter_handoff() {
        let adapters = crate::wan::interface::candidates(true);
        assert!(!adapters.is_empty());
        for ip in adapters {
            verify_probe_handoff(ip).await;
        }
    }

    #[test]
    fn fastest_valid_reply_wins_but_port_prediction_uses_send_order() {
        let mut requests: Vec<_> = (1..=3)
            .map(|i| Request {
                name: format!("test-{i}"),
                to: format!("127.0.0.{i}:3478").parse().unwrap(),
                tx_id: [i; 12],
                answered: false,
            })
            .collect();
        let slow = requests[0].to;
        let fast = requests[1].to;
        let invalid = reply(&build_stun_binding_request(&[1; 12]), 8888);
        assert!(accept_reply(&mut requests, fast, &invalid).is_none());
        let ok = reply(&build_stun_binding_request(&[2; 12]), 8889);
        let mut private = ok.clone();
        private[28..].copy_from_slice(&[100, 64, 1, 2]);
        assert!(accept_reply(&mut requests, fast, &private).is_none());
        let first = accept_reply(&mut requests, fast, &ok).unwrap();
        assert_eq!(first.server, "test-2");
        assert_eq!(first.addr.port(), 8889);
        assert!(accept_reply(&mut requests, fast, &ok).is_none());
        let other = accept_reply(&mut requests, slow, &invalid).unwrap();
        assert_eq!(predict_adjacent_port(&first, &other).unwrap().port(), 8890);
        let distant = Sample {
            addr: first.addr,
            server: "test-3".into(),
            sequence: 2,
        };
        assert!(predict_adjacent_port(&other, &distant).is_none());
    }

    #[tokio::test]
    async fn trickle_ice_allows_a_slower_provider_to_return() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            let mut req = [0u8; 20];
            let (_, dst) = server.recv_from(&mut req).await.unwrap();
            // A typical public provider on this network needs over 300ms.
            tokio::time::sleep(Duration::from_millis(325)).await;
            tx.send(Datagram {
                destination: dst,
                source: addr,
                data: reply(&req, 9000),
            })
            .await
            .unwrap();
        });
        let mapped = first_for_ice(&socket, Some(rx), &[&addr.to_string()]).await;
        assert_eq!(mapped.unwrap().port(), 9000);
        task.await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn split_exit_collects_a_confirmation_but_normal_and_ice_races_finish_early() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let servers = [
            UdpSocket::bind("127.0.0.1:0").await.unwrap(),
            UdpSocket::bind("127.0.0.2:0").await.unwrap(),
            UdpSocket::bind("127.0.0.3:0").await.unwrap(),
        ];
        for (grace, split, count) in [
            (Duration::ZERO, true, 1),
            (DIAL_GRACE, false, 2),
            (DIAL_GRACE, true, 3),
        ] {
            let mut lookups = Lookups::new();
            for server in &servers {
                let addr = server.local_addr().unwrap();
                lookups.spawn(async move { Some((addr.to_string(), addr)) });
            }
            // Wait for all requests, then queue the responses in a known
            // order, independent of the order of DNS resolution.
            let (tx, rx) = mpsc::channel(3);
            let respond = async {
                let mut requests = [[0; 20]; 3];
                for (server, req) in servers.iter().zip(&mut requests) {
                    let (_, from) = server.recv_from(req).await.unwrap();
                    assert_eq!(from, socket.local_addr().unwrap());
                }
                for (i, req) in requests.iter().enumerate() {
                    let mut data = reply(req, 9000);
                    if split && i == 0 {
                        data[31] = 226;
                    }
                    tx.try_send(Datagram {
                        destination: socket.local_addr().unwrap(),
                        source: servers[i].local_addr().unwrap(),
                        data,
                    })
                    .unwrap();
                }
            };
            let race = collect(&socket, lookups, grace, Some(rx), RACE_LIMIT);
            let (result, _) = timeout(Duration::from_secs(2), async {
                tokio::join!(race, respond)
            })
            .await
            .unwrap();
            assert_eq!(result.queried, 3);
            assert_eq!(result.samples.len(), count);
            if count == 3 {
                assert_eq!(result.samples[0].addr, result.samples[1].addr);
                assert_ne!(result.samples[0].addr, result.samples[2].addr);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn live_socket_reselects_after_the_fast_provider_goes_silent() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.2:0").await.unwrap();
        let names = [
            a.local_addr().unwrap().to_string(),
            b.local_addr().unwrap().to_string(),
        ];
        let candidates = [names[0].as_str(), names[1].as_str()];
        for winner in [1, 0] {
            let respond = async {
                let mut buf_a = [0; 20];
                let mut buf_b = [0; 20];
                let (_, from) = a.recv_from(&mut buf_a).await.unwrap();
                let (_, other) = b.recv_from(&mut buf_b).await.unwrap();
                assert_eq!(from, other);
                let (server, buf) = if winner == 0 {
                    (&a, buf_a)
                } else {
                    (&b, buf_b)
                };
                server
                    .send_to(&reply(&buf, 9000 + winner as u16), from)
                    .await
                    .unwrap();
            };
            let race = collect(
                &socket,
                resolve_all(&candidates),
                Duration::ZERO,
                None,
                RACE_LIMIT,
            );
            let (result, _) = timeout(Duration::from_secs(2), async {
                tokio::join!(race, respond)
            })
            .await
            .unwrap();
            assert_eq!(result.samples[0].server, names[winner]);
            assert_eq!(result.samples[0].addr.port(), 9000 + winner as u16);
        }
    }

    #[tokio::test]
    async fn valid_binding_finishes_while_another_dns_lookup_is_stalled() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut lookups = JoinSet::new();
        lookups.spawn(std::future::pending());
        lookups.spawn(async move { Some(("local".into(), addr)) });
        let task = tokio::spawn(async move {
            let mut req = [0u8; 20];
            let (_, from) = server.recv_from(&mut req).await.unwrap();
            other.send_to(&reply(&req, 5555), from).await.unwrap();
            let mut wrong = req;
            wrong[8] ^= 1;
            server.send_to(&reply(&wrong, 6666), from).await.unwrap();
            server.send_to(&reply(&req, 0), from).await.unwrap();
            server.send_to(&reply(&req, 7777), from).await.unwrap();
        });
        let start = Instant::now();
        let result = timeout(
            DNS_LIMIT,
            collect(&socket, lookups, DIAL_GRACE, None, RACE_LIMIT),
        )
        .await
        .unwrap();
        eprintln!("STUN with stalled DNS completed in {:?}", start.elapsed());
        assert_eq!(result.queried, 1);
        assert_eq!(result.samples.len(), 1);
        assert_eq!(
            result.samples[0].addr,
            "113.88.70.225:7777".parse().unwrap()
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn aliases_are_one_observation_and_do_not_hold_up_the_socket() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let mut lookups = JoinSet::new();
        lookups.spawn(async { None });
        for _ in 0..2 {
            lookups.spawn(async move { Some(("local".into(), addr)) });
        }
        let task = tokio::spawn(async move {
            let mut req = [0u8; 20];
            let (_, from) = server.recv_from(&mut req).await.unwrap();
            server.send_to(&reply(&req, 8888), from).await.unwrap();
            server
        });
        let result = collect(&socket, lookups, DIAL_GRACE, None, RACE_LIMIT).await;
        assert_eq!(result.queried, 1);
        assert_eq!(result.samples.len(), 1);
        assert_eq!(
            result.samples[0].addr,
            "113.88.70.225:8888".parse().unwrap()
        );
        let server = task.await.unwrap();
        assert_eq!(
            server.try_recv_from(&mut [0; 20]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
