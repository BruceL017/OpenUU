//! Per-socket races for native and WebRTC hosts. Never reuse an IP:port
//! measured on another socket, or assume the previous network is still fast.
use std::net::SocketAddr;
use std::time::Duration;

use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep_until, timeout, Instant};

use super::{addr_priority, build_stun_binding_request, parse_stun_binding_response, STUN_SERVERS};

const DNS_LIMIT: Duration = Duration::from_millis(320);
const REPLY_LIMIT: Duration = Duration::from_millis(580);
const RACE_LIMIT: Duration = DNS_LIMIT.saturating_add(REPLY_LIMIT);
pub(super) const DIAL_GRACE: Duration = Duration::from_millis(95);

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

pub(super) async fn probe(socket: &UdpSocket, second_reply_grace: Duration) -> ProbeResult {
    collect(
        socket,
        resolve_all(STUN_SERVERS),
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
    let mut lookups = JoinSet::new();
    for &server in servers {
        let name = server.to_owned();
        lookups.spawn(async move {
            let addr = timeout(DNS_LIMIT, tokio::net::lookup_host(name.as_str()))
                .await
                .ok()?
                .ok()?
                .find(SocketAddr::is_ipv4)?;
            Some((name, addr))
        });
    }
    lookups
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

async fn collect(
    socket: &UdpSocket,
    mut lookups: Lookups,
    second_reply_grace: Duration,
    mut replies: Option<mpsc::Receiver<Datagram>>,
    limit: Duration,
) -> ProbeResult {
    let mut requests: Vec<Request> = Vec::with_capacity(lookups.len());
    let mut samples = Vec::with_capacity(2);
    let start = Instant::now();
    let mut deadline = start + limit;
    let mut buf = [0u8; 2048];
    while !lookups.is_empty() || samples.len() < requests.len() {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => break,
            packet = receive(socket, &mut replies, &mut buf), if samples.len() < requests.len() => {
                let Some((n, from)) = packet else { break };
                let Some(sample) = accept_reply(&mut requests, from, &buf[..n]) else { continue };
                if samples.is_empty() {
                    tracing::debug!(server = %sample.server,
                        elapsed_ms = start.elapsed().as_millis() as u64, "first valid STUN reply");
                }
                samples.push(sample);
                if second_reply_grace.is_zero() || have_mapping(&mut samples) { break; }
                deadline = deadline.min(Instant::now() + second_reply_grace);
            }
            result = lookups.join_next(), if !lookups.is_empty() => {
                if lookups.is_empty() {
                    deadline = deadline.min(Instant::now() + REPLY_LIMIT);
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
        let race = probe(&socket, Duration::ZERO).await;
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
        let classification = crate::wan::diagnose_nat_type().await;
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
