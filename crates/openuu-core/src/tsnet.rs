//! In-process tsnet adapter for Quinn. Only explicit experimental builds with a
//! private state directory opt in. No network interfaces or proxy ports.
use crate::identity::DeviceIdentity;
use crate::ts_socket::address;
pub use crate::ts_socket::tail_ip;
use quinn::Endpoint;
use std::{
    ffi::{c_char, CString},
    future::Future,
    io,
    net::IpAddr,
    os::fd::IntoRawFd,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};
use tokio::net::UnixDatagram;

extern "C" {
    fn openuu_ts_open(
        fd: i32,
        directory: *const c_char,
        control: *const c_char,
        hostname: *const c_char,
        auth: *const c_char,
        port: u16,
    ) -> usize;
    fn openuu_ts_lookup(directory: *const c_char, hostname: *const c_char) -> u64;
    fn openuu_ts_direct(peer: u32) -> i32;
    fn openuu_ts_close(handle: usize);
}

#[derive(Debug)]
struct Bridge(usize);
impl Drop for Bridge {
    fn drop(&mut self) {
        // The handle is owned by this non-clonable guard, including during enrollment.
        unsafe { openuu_ts_close(self.0) }
    }
}

pub fn state_dir() -> Option<PathBuf> {
    std::env::var_os("OPENUU_TSNET_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| managed_url().map(|_| DeviceIdentity::default_config_dir().join("tsnet")))
}

pub fn managed_url() -> Option<String> {
    #[cfg(test)]
    return None;
    #[cfg(not(test))]
    std::env::var("OPENUU_HEADSCALE_URL")
        .ok()
        .or_else(|| option_env!("OPENUU_HEADSCALE_URL").map(String::from))
        .filter(|s| !s.is_empty())
}

fn node_name(id: &str) -> io::Result<String> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid OpenUU endpoint"));
    }
    Ok(format!("ou-{}", &id[..32]))
}

fn node_dir(root: &Path, id: &DeviceIdentity, control: &str) -> PathBuf {
    root.join(crate::identity::sha256_hex(
        format!("{}:{}", control, id.endpoint_id_str()).as_bytes(),
    ))
}

async fn enroll(id: &DeviceIdentity, control: &str) -> io::Result<String> {
    let mut url = reqwest::Url::parse(control).map_err(io::Error::other)?;
    if url.scheme() != "https"
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(io::Error::other("Headscale requires an HTTPS origin"));
    }
    url.set_port(Some(9443))
        .map_err(|_| io::Error::other("bad broker port"))?;
    let mut client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6));
    if let Some(ca) = std::env::var_os("OPENUU_HEADSCALE_CA_FILE") {
        client = client.add_root_certificate(
            reqwest::Certificate::from_pem(&std::fs::read(ca)?).map_err(io::Error::other)?,
        );
    }
    let client = client.build().map_err(io::Error::other)?;
    let endpoint = id.endpoint_id_str();
    let header = "X-OpenUU-Endpoint";
    url.set_path("/challenge");
    let challenge = client
        .get(url.clone())
        .header(header, &endpoint)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(io::Error::other)?
        .text()
        .await
        .map_err(io::Error::other)?;
    if challenge.len() != 64 || !challenge.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid enrollment challenge"));
    }
    let proof = id
        .iroh_secret
        .sign(format!("openuu-headscale-v1:{endpoint}:{challenge}").as_bytes());
    url.set_path("/join");
    let key = client
        .post(url)
        .header(header, endpoint)
        .body(proof.to_bytes().to_vec())
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(io::Error::other)?
        .text()
        .await
        .map_err(io::Error::other)?;
    if key.is_empty() || key.len() > 512 {
        return Err(io::Error::other("invalid enrollment response"));
    }
    Ok(key)
}

pub async fn lookup(id: &DeviceIdentity, remote: &str) -> io::Result<(std::net::Ipv4Addr, u8)> {
    let control = managed_url().ok_or_else(|| io::Error::other("Headscale disabled"))?;
    let root = state_dir().ok_or_else(|| io::Error::other("missing state directory"))?;
    let dir = node_dir(&root, id, &control);
    let dir = CString::new(dir.as_os_str().as_encoded_bytes())?;
    let name = CString::new(node_name(remote)?)?;
    let result = tokio::task::spawn_blocking(move || unsafe {
        openuu_ts_lookup(dir.as_ptr(), name.as_ptr())
    })
    .await
    .map_err(io::Error::other)?;
    if result == 0 {
        return Err(io::Error::other("peer not in Headscale network"));
    }
    Ok(((result as u32).into(), (result >> 32) as u8))
}

pub fn is_overlay(ip: IpAddr) -> bool {
    tail_ip(ip) && state_dir().is_some()
}

pub fn is_direct(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else { return false };
    unsafe { openuu_ts_direct(u32::from(v4)) == 1 }
}

pub async fn bind(
    identity: Option<&DeviceIdentity>,
    dir: &Path,
    port: u16,
    server: Option<quinn::ServerConfig>,
) -> io::Result<Endpoint> {
    #[cfg(not(test))]
    let control = managed_url().unwrap_or_else(|| "https://controlplane.tailscale.com".to_owned());
    #[cfg(test)]
    let control = std::env::var("OPENUU_TEST_CONTROL")
        .map_err(|_| io::Error::other("missing local test control"))?;
    #[cfg(test)]
    if !control.starts_with("http://127.0.0.1:") {
        return Err(io::Error::other("test control must be on loopback"));
    }
    // Serialize first enrollment so concurrent host/client binds share one key.
    static ENROLL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let managed = managed_url().is_some();
    let _guard = if managed {
        Some(ENROLL.lock().await)
    } else {
        None
    };
    let (dir, hostname, key) = if managed {
        let id = identity.ok_or_else(|| io::Error::other("missing OpenUU device identity"))?;
        let dir = node_dir(dir, id, &control);
        let key = if dir.join("joined").exists() && dir.join("tailscaled.state").exists() {
            String::new()
        } else {
            enroll(id, &control).await?
        };
        (dir, node_name(&id.endpoint_id_str())?, key)
    } else {
        (dir.to_path_buf(), String::new(), String::new())
    };
    let hostname = CString::new(hostname)?;
    let key = CString::new(key)?;
    let control = CString::new(control)?;
    let path = CString::new(dir.as_os_str().as_encoded_bytes())?;
    let (pipe, peer) = UnixDatagram::pair()?;
    // Darwin defaults to a 4 KiB AF_UNIX receive queue (only three full frames).
    for endpoint in [&pipe, &peer] {
        socket2::SockRef::from(endpoint).set_recv_buffer_size(512 * 1024)?;
    }
    // Go owns the fd even on failure and copies all C strings before returning.
    let handle = unsafe {
        openuu_ts_open(
            peer.into_std()?.into_raw_fd(),
            path.as_ptr(),
            control.as_ptr(),
            hostname.as_ptr(),
            key.as_ptr(),
            port,
        )
    };
    if handle == 0 {
        return Err(io::Error::other("tsnet socket setup failed"));
    }
    let bridge = Bridge(handle);
    let mut first = [0; 256];
    let n = tokio::time::timeout(Duration::from_secs(30), pipe.recv(&mut first)).await??;
    if n > 0 && first[0] == 0 {
        return Err(io::Error::other(
            String::from_utf8_lossy(&first[1..n]).into_owned(),
        ));
    }
    if n != 6 || !tail_ip(address(&first).ip()) {
        return Err(io::Error::other("invalid tsnet address"));
    }
    if managed && !key.as_bytes().is_empty() {
        std::fs::write(dir.join("joined"), b"1")?;
    }
    crate::ts_socket::endpoint(address(&first), pipe, bridge, server)
}

// Keep the pending bind across LAN arrivals. Dropping this state cancels
// enrollment or closes the second listener together with the primary one.
type Bind = Pin<Box<dyn Future<Output = crate::error::Result<Endpoint>> + Send>>;
#[derive(Default)]
pub struct Host {
    starting: Option<Bind>,
    endpoint: Option<Endpoint>,
}

impl Host {
    pub fn new(identity: crate::identity::DeviceIdentity, port: u16) -> Self {
        let Some(dir) = state_dir() else {
            return Self::default();
        };
        Self {
            starting: Some(Box::pin(async move {
                crate::transport::bind_tsnet_host(&identity, &dir, port).await
            })),
            endpoint: None,
        }
    }

    pub async fn accept(&mut self, report: impl Fn(&str)) -> quinn::Incoming {
        if let Some(starting) = self.starting.as_mut() {
            match starting.await {
                Ok(ep) => {
                    if let Ok(addr) = ep.local_addr() {
                        report(&format!("OpenUU tsnet: {addr}"));
                    }
                    self.endpoint = Some(ep);
                }
                Err(err) => report(&format!("OpenUU tsnet unavailable: {err}")),
            }
            self.starting = None;
        }
        if let Some(ep) = self.endpoint.as_ref() {
            if let Some(incoming) = ep.accept().await {
                return incoming;
            }
            self.endpoint = None;
        }
        std::future::pending().await
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if let Some(ep) = &self.endpoint {
            ep.close(0u32.into(), b"host stopped");
        }
    }
}
