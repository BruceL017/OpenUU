//! Only peers attested by the selected local provider are route candidates.
//! The private socket path and network inventory never enter public tickets.
use crate::{
    identity::DeviceIdentity, transport::quinn_server_config, ts_socket, wan::OpenUUTicket,
};
use quinn::Endpoint;
use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
use serde::Deserialize;
use std::{
    ffi::{c_char, CStr},
    io::{self, IoSlice},
    mem::MaybeUninit,
    net::{IpAddr, SocketAddr},
    os::fd::AsFd,
    sync::LazyLock,
    time::Duration,
};
use tokio::{
    net::{UnixDatagram, UnixStream},
    sync::watch,
};

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Peer {
    pub ip: IpAddr,
    name: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    direct: bool,
    #[serde(default)]
    dns: String,
}
#[derive(Default, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Network {
    pub only: bool,
    pub local: Option<IpAddr>,
    pub plugin: bool,
    pub socket: Option<String>,
    pub peers: Vec<Peer>,
}
static NETWORK: LazyLock<watch::Sender<Network>> =
    LazyLock::new(|| watch::channel(Network::default()).0);
pub fn current() -> Network {
    NETWORK.borrow().clone()
}

impl Network {
    pub fn peer(&self, ip: IpAddr) -> Option<&Peer> {
        self.peers.iter().find(|p| p.ip == ip)
    }
    pub fn address(&self, name: &str) -> Option<IpAddr> {
        if let Ok(ip) = name.parse() {
            return self.peer(ip).map(|p| p.ip);
        }
        // Never treat an OpenUU code, ticket or identity as an unpinned peer name.
        if crate::identity::normalize_device_code(name).len() == 9
            || name.starts_with(crate::wan::TICKET_PREFIX)
            || (name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
            || uuid::Uuid::parse_str(name).is_ok()
        {
            return None;
        }
        let name = name.trim_end_matches('.');
        self.unique(|p| {
            !name.is_empty()
                && (p.name.eq_ignore_ascii_case(name)
                    || p.dns.trim_end_matches('.').eq_ignore_ascii_case(name))
        })
    }
    fn unique(&self, predicate: impl Fn(&Peer) -> bool) -> Option<IpAddr> {
        let mut iter = self.peers.iter().filter(|p| predicate(p));
        let first = iter.next()?.ip;
        iter.next().is_none().then_some(first)
    }
    pub fn candidate(&self, t: &OpenUUTicket) -> Option<SocketAddr> {
        if t.lan_quic_port == 0
            || t.endpoint_id.len() != 64
            || !t.endpoint_id.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
        let host = format!("ou-{}", &t.endpoint_id[..32]);
        let ip = self
            .unique(|p| !t.device_id.is_empty() && p.device == t.device_id)
            .or_else(|| self.unique(|p| p.name == host))?;
        Some(SocketAddr::new(ip, t.lan_quic_port))
    }
    pub fn pin(&self, id: &DeviceIdentity, ip: IpAddr) -> Option<String> {
        let peer = self.peer(ip)?;
        id.trusted_peers
            .get(&peer.device)
            .map(|p| p.cert_fingerprint.clone())
            .filter(|s| !s.is_empty())
    }
}

pub fn path(ip: IpAddr) -> Option<bool> {
    NETWORK.borrow().peer(ip).map(|p| p.direct)
}

/// Swift passes only filtered local status. Empty snapshots clear stale routes.
#[no_mangle]
pub unsafe extern "C" fn openuu_set_tailscale_json(json: *const c_char) -> i32 {
    if json.is_null() {
        return -1;
    }
    let Ok(mut network) = serde_json::from_slice::<Network>(CStr::from_ptr(json).to_bytes()) else {
        return -2;
    };
    network.peers.retain(|p| ts_socket::tail_ip(p.ip));
    if !network.plugin {
        network.socket = None
    }
    NETWORK.send_if_modified(|n| {
        if *n != network {
            *n = network;
            true
        } else {
            false
        }
    });
    0
}

// Keep the control stream alive until the last QUIC socket reference drops.
// A separate connected datagram FD preserves message boundaries and backpressure.
pub async fn bind(
    path: &str,
    port: u16,
    server: Option<quinn::ServerConfig>,
) -> io::Result<Endpoint> {
    tokio::time::timeout(Duration::from_secs(4), async {
        let stream = UnixStream::connect(path).await?;
        let (pipe, peer) = UnixDatagram::pair()?;
        for fd in [&pipe, &peer] {
            socket2::SockRef::from(fd).set_recv_buffer_size(512 * 1024)?;
        }
        let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut buf);
        let fd = [peer.as_fd()];
        if !ancillary.push(SendAncillaryMessage::ScmRights(&fd)) {
            return Err(io::Error::other("cannot attach tsnet socket"));
        }
        let [hi, lo] = port.to_be_bytes();
        stream.writable().await?;
        if sendmsg(
            &stream,
            &[IoSlice::new(&[1, hi, lo])],
            &mut ancillary,
            SendFlags::empty(),
        )? != 3
        {
            return Err(io::Error::other("short tsnet request"));
        }
        drop(peer);
        let mut data = [0; 64];
        let n = pipe.recv(&mut data).await?;
        let addr = ts_socket::address(&data);
        if n != 6
            || !ts_socket::tail_ip(addr.ip())
            || addr.port() == 0
            || (port != 0 && addr.port() != port)
        {
            return Err(io::Error::other("invalid Tailscale bind reply"));
        }
        ts_socket::endpoint(addr, pipe, stream, server)
    })
    .await?
}

impl Network {
    // A pending dial must not silently switch providers when settings change.
    pub async fn endpoint(&self, ip: IpAddr) -> io::Result<Endpoint> {
        let unavailable = || io::Error::other("Tailscale peer unavailable");
        if self.peer(ip).is_none() {
            return Err(unavailable());
        }
        if self.plugin {
            return bind(self.socket.as_deref().ok_or_else(unavailable)?, 0, None).await;
        }
        let local = self
            .local
            .filter(|ip| ts_socket::tail_ip(*ip))
            .ok_or_else(unavailable)?;
        Endpoint::client(SocketAddr::new(local, 0))
    }
}

pub async fn client(ip: IpAddr) -> io::Result<Option<Endpoint>> {
    if !ts_socket::tail_ip(ip) {
        return Ok(None);
    }
    let n = current();
    if n.plugin || n.peer(ip).is_some() {
        return n.endpoint(ip).await.map(Some);
    }
    Ok(None)
}

pub struct Host {
    changes: watch::Receiver<Network>,
    endpoint: Option<(String, Endpoint)>,
    identity: DeviceIdentity,
    port: u16,
}
impl Host {
    pub fn new(identity: DeviceIdentity, port: u16) -> Self {
        Self {
            changes: NETWORK.subscribe(),
            endpoint: None,
            identity,
            port,
        }
    }
    pub async fn accept(&mut self) -> quinn::Incoming {
        loop {
            let path = self.changes.borrow_and_update().socket.clone();
            if self.endpoint.as_ref().map(|(p, _)| p) != path.as_ref() {
                if let Some((_, ep)) = self.endpoint.take() {
                    ep.close(0u32.into(), b"plugin stopped");
                }
                if let Some(path) = path {
                    if let Ok(mut cfg) = quinn_server_config(&self.identity) {
                        cfg.transport_config(crate::transport::wan_transport_config());
                        if let Ok(ep) = bind(&path, self.port, Some(cfg)).await {
                            self.endpoint = Some((path, ep));
                            continue;
                        }
                    }
                    tokio::select! { _=self.changes.changed()=>{}, _=tokio::time::sleep(Duration::from_secs(2))=>{} }
                    continue;
                }
            }
            tokio::select! {
               _=self.changes.changed()=>{},
               Some(incoming)=async{self.endpoint.as_ref()?.1.accept().await},if self.endpoint.is_some()=>return incoming,
            }
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if let Some((_, ep)) = &self.endpoint {
            ep.close(0u32.into(), b"host stopped");
        }
    }
}

impl Network {
    pub fn private_target(
        &self,
        id: &DeviceIdentity,
        target: &str,
        default_port: u16,
    ) -> Option<(SocketAddr, Option<String>)> {
        let (host, port) = crate::ffi::split_host_and_port(target, default_port);
        if let Some(ip) = self.address(&host) {
            return Some((SocketAddr::new(ip, port), self.pin(id, ip)));
        }
        let (device, addr, fp) = if let Ok(ticket) = OpenUUTicket::decode(target) {
            let addr = self.candidate(&ticket)?;
            (ticket.device_id, addr, ticket.cert_fingerprint)
        } else {
            let tp = id.find_trusted_by_code_or_id(target)?;
            let addr = self
                .unique(|p| p.device == tp.device_id)
                .map(|ip| SocketAddr::new(ip, default_port))
                .or_else(|| self.candidate(&OpenUUTicket::decode(&tp.last_ticket).ok()?))?;
            (tp.device_id.clone(), addr, tp.cert_fingerprint.clone())
        };
        let pin = id
            .trusted_peers
            .get(&device)
            .map(|p| p.cert_fingerprint.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or(fp);
        (pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit())).then_some((addr, Some(pin)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_only_known_unique_peers() {
        let id = DeviceIdentity::ephemeral("Mac").unwrap();
        let mut n: Network = serde_json::from_str(
            r#"{"only":true,"peers":[{"name":"Mac","ip":"100.70.2.1","dns":"mac.demo.ts.net."}]}"#,
        )
        .unwrap();
        assert_eq!(
            n.private_target(&id, "Mac.demo.ts.net:2345", 39481)
                .unwrap()
                .0
                .to_string(),
            "100.70.2.1:2345"
        );
        for name in ["example.com", "100.64.0.1", "127.0.0.1", "123456789"] {
            assert!(n.private_target(&id, name, 39481).is_none());
        }
        let mut t = OpenUUTicket {
            v: 1,
            endpoint_id: id.endpoint_id_str(),
            device_id: id.device_id.clone(),
            device_code: id.device_code.clone(),
            device_name: "Mac".into(),
            cert_fingerprint: String::new(),
            direct_addrs: vec![],
            relay_urls: vec![],
            lan_quic_port: 39481,
        };
        n.peers[0].name = format!("ou-{}", &t.endpoint_id[..32]);
        assert!(n.private_target(&id, &t.encode().unwrap(), 39481).is_none());
        t.cert_fingerprint = id.cert_fingerprint.clone();
        assert_eq!(
            n.private_target(&id, &t.encode().unwrap(), 39481)
                .unwrap()
                .1
                .unwrap(),
            id.cert_fingerprint
        );
        n.peers.push(n.peers[0].clone());
        assert!(n.candidate(&t).is_none());
        assert!(n.address("mac.demo.ts.net").is_none());
    }
}
