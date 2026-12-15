//! Mobile clients have a system VPN, not the desktop CLI. Query only the local
//! Tailscale DNS stub, never the OS search list or a public fallback resolver.
use super::{
    hex64, host_label, DeviceIdentity, Network, OpenUUTicket, Peer, AMBIGUOUS, NOT_VISIBLE,
};
use crate::wan::tail_ip;
use simple_dns::{rdata::RData, Name, Packet, PacketFlag, Question, CLASS, RCODE, TYPE};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::atomic::{AtomicU8, Ordering},
    time::Duration,
};
use tokio::net::UdpSocket;

const QUAD: IpAddr = IpAddr::V4(Ipv4Addr::new(100, 100, 100, 100));
const VPN_REQUIRED: &str = "Tailscale VPN unavailable";
const DNS_REQUIRED: &str = "Tailscale MagicDNS unavailable";
static MODE: AtomicU8 = AtomicU8::new(0);

// 0 = off, 1 = race with OpenUU, 2 = Tailscale only.
#[no_mangle]
pub extern "C" fn openuu_set_mobile_tailscale(mode: u8) -> i32 {
    if mode > 2 {
        return -1;
    }
    MODE.store(mode, Ordering::Release);
    0
}

pub fn enabled() -> bool {
    MODE.load(Ordering::Acquire) != 0
}

// CGNAT alone is not evidence of a VPN. Probe route selection without sending
// a packet and require the source address to belong to a tunnel interface.
pub fn tunnel_source(destination: IpAddr) -> Option<IpAddr> {
    if !tail_ip(destination) {
        return None;
    }
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((destination, 53)).ok()?;
    let local = sock.local_addr().ok()?.ip();
    if !tail_ip(local) || local == QUAD || local == destination {
        return None;
    }
    if_addrs::get_if_addrs()
        .ok()?
        .iter()
        .any(|i| {
            i.ip() == local
                && (i.name.starts_with("utun")
                    || i.name.starts_with("tun")
                    || i.name.starts_with("tailscale"))
        })
        .then_some(local)
}

struct Resolver {
    local: IpAddr,
    server: SocketAddr,
}

impl Resolver {
    fn new(local: Option<IpAddr>) -> Result<Self, &'static str> {
        Ok(Self {
            local: local.ok_or(VPN_REQUIRED)?,
            server: SocketAddr::new(QUAD, 53),
        })
    }

    async fn query(&self, name: &str, kind: TYPE) -> Option<String> {
        let id = rand::random();
        let question = Question::new(Name::new(name).ok()?, kind.into(), CLASS::IN.into(), false);
        let mut query = Packet::new_query(id);
        query.questions.push(question.clone());
        let data = query.build_bytes_vec().ok()?;
        let socket = UdpSocket::bind((self.local, 0)).await.ok()?;
        socket.connect(self.server).await.ok()?;
        socket.send(&data).await.ok()?;
        let mut buf = [0u8; 4096];
        let n = tokio::time::timeout(Duration::from_millis(950), socket.recv(&mut buf))
            .await
            .ok()?
            .ok()?;
        let answer = Packet::parse(&buf[..n]).ok()?;
        if answer.id() != id
            || !answer.has_flags(PacketFlag::RESPONSE)
            || answer.has_flags(PacketFlag::TRUNCATION)
            || answer.rcode() != RCODE::NoError
            || answer.questions.len() != 1
            || answer.questions[0].qname != question.qname
            || answer.questions[0].qtype != question.qtype
            || answer.questions[0].qclass != question.qclass
        {
            return None;
        }
        let mut records = answer
            .answers
            .into_iter()
            .filter(|r| r.class == CLASS::IN && r.name.to_string().eq_ignore_ascii_case(name))
            .filter_map(|r| match (kind, r.rdata) {
                (TYPE::PTR, RData::PTR(ptr)) => Some(ptr.0.to_string().to_ascii_lowercase()),
                (TYPE::A, RData::A(a)) => Some(Ipv4Addr::from(a.address).to_string()),
                _ => None,
            });
        let first = records.next()?;
        records.all(|record| record == first).then_some(first)
    }

    async fn reverse(&self, ip: IpAddr) -> Option<String> {
        let IpAddr::V4(addr) = ip else {
            return None;
        };
        let [a, b, c, d] = addr.octets();
        let fqdn = self
            .query(&format!("{d}.{c}.{b}.{a}.in-addr.arpa"), TYPE::PTR)
            .await?;
        let (host, suffix) = fqdn.split_once('.')?;
        if !valid_label(host) || !suffix.strip_suffix(".ts.net").is_some_and(valid_label) {
            return None;
        }
        Some(fqdn)
    }

    async fn suffix(&self) -> Result<String, &'static str> {
        self.reverse(self.local)
            .await
            .and_then(|fqdn| fqdn.split_once('.').map(|(_, s)| s.to_string()))
            .ok_or(DNS_REQUIRED)
    }

    async fn peer(&self, label: &str, suffix: &str) -> Option<Peer> {
        if !valid_label(label) {
            return None;
        }
        let fqdn = format!("{label}.{suffix}");
        let ip = self.query(&fqdn, TYPE::A).await?.parse().ok()?;
        if !tail_ip(ip) || ip == QUAD || ip == self.local {
            return None;
        }
        Some(node(ip, label, &fqdn))
    }

    async fn discover(&self, endpoint: &str, name: &str) -> Result<Vec<Peer>, &'static str> {
        let suffix = self.suffix().await?;
        let plugin = if hex64(endpoint) {
            format!("ou-{}", &endpoint[..32])
        } else {
            String::new()
        };
        let system = host_label(name);
        let (app, client) = tokio::join!(self.peer(&plugin, &suffix), self.peer(&system, &suffix));
        let mut peers = Vec::new();
        if let Some(p) = app {
            peers.push(p);
        }
        if let Some(p) = client {
            if peers.iter().any(|n| n.ip == p.ip && n.name != p.name) {
                return Err(AMBIGUOUS);
            }
            if !peers.contains(&p) {
                peers.push(p);
            }
        }
        Ok(peers)
    }
}

fn node(ip: IpAddr, name: &str, dns: &str) -> Peer {
    Peer {
        ip,
        name: name.into(),
        dns: dns.into(),
        device: String::new(),
        active: false,
        direct: false,
    }
}

fn valid_label(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Network {
    pub(super) async fn discover(
        &mut self,
        endpoint: &str,
        name: &str,
    ) -> Result<(), &'static str> {
        self.peers = Resolver::new(self.local)?.discover(endpoint, name).await?;
        Ok(())
    }
}

pub async fn for_target(
    id: &DeviceIdentity,
    raw: &str,
    port: u16,
) -> Result<Network, &'static str> {
    let mode = MODE.load(Ordering::Acquire);
    let mut net = Network {
        only: mode == 2,
        ..Network::default()
    };
    if mode == 0 {
        return Ok(net);
    }
    let (host, _) = crate::ffi::split_host_and_port(raw, port);
    let ip = host.parse::<IpAddr>().ok();
    let dns = host.trim_end_matches('.').to_ascii_lowercase();
    let code = crate::identity::normalize_device_code(raw);
    if !net.only && !ip.is_some_and(tail_ip) && !dns.ends_with(".ts.net") {
        return Ok(net);
    }
    net.local = tunnel_source(QUAD);
    let resolver = Resolver::new(net.local)?;
    if code.len() == 9 {
        return Ok(net);
    }
    if let Some(ip) = ip {
        if !tail_ip(ip) || ip == QUAD || ip == resolver.local {
            return Err(NOT_VISIBLE);
        }
        let fqdn = resolver.reverse(ip).await.ok_or(NOT_VISIBLE)?;
        net.peers.push(node(ip, &host, &fqdn));
    } else if let Ok(t) = OpenUUTicket::decode(raw) {
        net.discover(&t.endpoint_id, &t.device_name).await?;
    } else if let Some(peer) = id.find_trusted_by_code_or_id(raw) {
        net.discover(&peer.endpoint_id, &peer.device_name).await?;
    } else {
        let suffix = resolver.suffix().await?;
        let label = dns.strip_suffix(&format!(".{suffix}")).unwrap_or(&dns);
        let peer = resolver.peer(label, &suffix).await.ok_or(NOT_VISIBLE)?;
        net.peers.push(peer);
    }
    Ok(net)
}

pub async fn candidate(ticket: &OpenUUTicket) -> io::Result<(SocketAddr, quinn::Endpoint)> {
    let mut net = Network {
        local: tunnel_source(QUAD),
        ..Network::default()
    };
    net.discover(&ticket.endpoint_id, &ticket.device_name)
        .await
        .map_err(io::Error::other)?;
    let addr = net
        .candidate(ticket)
        .ok_or_else(|| io::Error::other(NOT_VISIBLE))?;
    Ok((addr, net.endpoint(addr.ip()).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use simple_dns::{rdata::PTR, ResourceRecord};

    // Exercise the wire format and validation without a live tailnet.
    async fn stub(records: &'static [(&'static str, &'static str)]) -> Resolver {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            for _ in records {
                let (size, from) = server.recv_from(&mut buf).await.unwrap();
                let request = Packet::parse(&buf[..size]).unwrap();
                let q = &request.questions[0];
                let host = q.qname.to_string();
                let value = records.iter().find(|(key, _)| *key == host).unwrap().1;
                let mut answer = Packet::new_reply(request.id() ^ u16::from(value == "wrong-id"));
                if value == "truncated" {
                    answer.set_flags(PacketFlag::TRUNCATION);
                }
                answer.questions.push(q.clone());
                for val in value.split(',') {
                    let data = if host.ends_with(".arpa") {
                        assert_eq!(q.qtype, TYPE::PTR.into());
                        RData::PTR(PTR(Name::new(val).unwrap()))
                    } else {
                        assert_eq!(q.qtype, TYPE::A.into());
                        RData::A(
                            val.parse::<Ipv4Addr>()
                                .unwrap_or(Ipv4Addr::new(100, 64, 0, 1))
                                .into(),
                        )
                    };
                    answer
                        .answers
                        .push(ResourceRecord::new(q.qname.clone(), CLASS::IN, 60, data));
                }
                server
                    .send_to(&answer.build_bytes_vec().unwrap(), from)
                    .await
                    .unwrap();
            }
        });
        Resolver {
            local: addr.ip(),
            server: addr,
        }
    }

    #[tokio::test]
    async fn matches_plugin_before_system_client() {
        let resolver = stub(&[
            ("1.0.0.127.in-addr.arpa", "phone.home.ts.net"),
            (
                "ou-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.home.ts.net",
                "100.64.0.1",
            ),
            ("work-mac.home.ts.net", "100.64.0.2"),
        ])
        .await;
        let endpoint = "a".repeat(64);
        let peers = resolver
            .discover(&endpoint, "Work Mac.local")
            .await
            .unwrap();
        assert_eq!(peers.len(), 2);
        let net = Network {
            peers,
            ..Network::default()
        };
        assert_eq!(
            net.match_ip("", &endpoint, "Work Mac").unwrap().to_string(),
            "100.64.0.1"
        );
        assert_eq!(
            net.match_ip("", "", "Work Mac").unwrap().to_string(),
            "100.64.0.2"
        );
    }

    #[tokio::test]
    async fn rejects_untrusted_or_ambiguous_dns() {
        let resolver = stub(&[
            ("1.0.0.127.in-addr.arpa", "phone.home.ts.net.example"),
            ("outside.home.ts.net", "192.168.1.2"),
            ("local.home.ts.net", "100.100.100.100"),
            ("duplicate.home.ts.net", "100.64.0.1,100.64.0.2"),
            ("invalid.home.ts.net", "wrong-id"),
            ("short.home.ts.net", "truncated"),
        ])
        .await;
        assert_eq!(resolver.suffix().await, Err(DNS_REQUIRED));
        for label in [
            "outside",
            "local",
            "duplicate",
            "invalid",
            "short",
            "bad.example",
        ] {
            assert!(
                resolver.peer(label, "home.ts.net").await.is_none(),
                "{label}"
            );
        }
    }
}
