//! Shared datagram adapter for the optional helper and the static lab build.
use quinn::{
    udp::{RecvMeta, Transmit},
    AsyncUdpSocket, Endpoint, EndpointConfig, UdpPoller,
};
use std::{
    future::Future,
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{ready, Context, Poll},
};
use tokio::io::ReadBuf;
#[cfg(unix)]
use tokio::net::UnixDatagram as Pipe;
#[cfg(windows)]
pub use windows_pipe::Pipe;
#[cfg(windows)]
mod windows_pipe;

pub fn tail_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if matches!(v.octets(), [100, 64..=127, _, _]))
}

#[derive(Debug)]
struct Socket {
    local: SocketAddr,
    pipe: Pipe,
    _bridge: Box<dyn std::fmt::Debug + Send + Sync>,
}

pub fn address(data: &[u8]) -> SocketAddr {
    SocketAddr::from((
        [data[0], data[1], data[2], data[3]],
        u16::from_be_bytes([data[4], data[5]]),
    ))
}

pub fn endpoint(
    local: SocketAddr,
    pipe: Pipe,
    bridge: impl std::fmt::Debug + Send + Sync + 'static,
    server: Option<quinn::ServerConfig>,
) -> io::Result<Endpoint> {
    let socket = Socket {
        local,
        pipe,
        _bridge: Box::new(bridge),
    };
    Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        server,
        Arc::new(socket),
        Arc::new(quinn::TokioRuntime),
    )
}

type Writable = Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>;
struct Poller(Arc<Socket>, Option<Writable>);
impl std::fmt::Debug for Poller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tsnet UDP poller")
    }
}
impl UdpPoller for Poller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.1.is_none() {
            let sock = self.0.clone();
            self.1 = Some(Box::pin(async move { sock.pipe.writable().await }));
        }
        let result = ready!(self.1.as_mut().unwrap().as_mut().poll(cx));
        self.1 = None;
        Poll::Ready(result)
    }
}

// Keep QUIC at the existing fixed 1200-byte MTU. No GSO, GRO or ECN on the private pair.
impl AsyncUdpSocket for Socket {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Poller(self, None))
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        let IpAddr::V4(ip) = t.destination.ip() else {
            return Err(io::Error::other("tsnet requires IPv4"));
        };
        if !tail_ip(ip.into()) || t.contents.len() > 1200 {
            return Err(io::Error::other("invalid tsnet datagram"));
        }
        let mut data = [0; 1206];
        data[..4].copy_from_slice(&ip.octets());
        data[4..6].copy_from_slice(&t.destination.port().to_be_bytes());
        data[6..6 + t.contents.len()].copy_from_slice(t.contents);
        // A full Darwin datagram queue returns ENOBUFS instead of WouldBlock.
        // Treat it like loss on UDP, so QUIC can recover without killing the socket.
        match self.pipe.try_send(&data[..6 + t.contents.len()]) {
            Ok(_) => Ok(()),
            Err(e)
                if e.raw_os_error() == Some(if cfg!(target_os = "macos") { 55 } else { 105 }) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut data = [0; 1206];
        let mut buf = ReadBuf::new(&mut data);
        ready!(self.pipe.poll_recv(cx, &mut buf))?;
        let frame = buf.filled();
        if frame.len() <= 6 || frame.len() - 6 > bufs[0].len() {
            return Poll::Ready(Err(io::Error::other("invalid tsnet frame")));
        }
        let len = frame.len() - 6;
        bufs[0][..len].copy_from_slice(&frame[6..]);
        meta[0] = RecvMeta {
            addr: address(frame),
            len,
            stride: len,
            ecn: None,
            dst_ip: Some(self.local.ip()),
        };
        Poll::Ready(Ok(1))
    }
}
