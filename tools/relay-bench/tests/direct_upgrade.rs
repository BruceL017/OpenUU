//! Exercise iroh's in-session path upgrade using only loopback sockets.
//! cargo test --manifest-path tools/relay-bench/Cargo.toml --test direct_upgrade
use iroh::{
    endpoint::{presets, NetReportConfig, PortmapperConfig},
    Endpoint, EndpointAddr, RelayConfig, RelayMap, RelayMode, RelayUrl,
};
use iroh_relay::server::{RelayConfig as ServerRelay, Server, ServerConfig};
use openuu_core::{
    error::OpenUUError,
    identity::DeviceIdentity,
    protocol::{pb, VideoCodec, VideoFrame, VIDEO_FLAG_KEYFRAME},
    transport::{
        accept_iroh_incoming_handshake, accept_iroh_session, connect_via_iroh, init_crypto,
        IncomingChannels, PeerSession, RelayBudget,
    },
    wan::{wan_quic_config, LinkMode, PinRateLimiter, ALPN_OPENUU},
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use tokio::{net::UdpSocket, sync::oneshot, time::timeout};

async fn endpoint(id: &DeviceIdentity, url: RelayUrl) -> Endpoint {
    bind_endpoint(id, url, Ipv4Addr::LOCALHOST.into(), None).await
}

async fn bind_endpoint(
    id: &DeviceIdentity,
    url: RelayUrl,
    ip: IpAddr,
    external: Option<SocketAddr>,
) -> Endpoint {
    // HTTP reachability of this one loopback relay is needed to select it as
    // home relay. No QUIC address discovery, gateway or captive portal probes.
    let mut report = NetReportConfig::minimal();
    report.https_probes = true;
    let builder = Endpoint::builder(presets::Minimal)
        .clear_address_lookup()
        .clear_ip_transports()
        .bind_addr(SocketAddr::new(ip, 0))
        .unwrap();
    let builder = match external {
        Some(addr) => builder.external_addr(addr),
        None => builder,
    };
    builder
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(report)
        .relay_mode(RelayMode::Custom(RelayMap::from_iter([RelayConfig::new(
            url, None,
        )])))
        .secret_key(id.iroh_secret.clone())
        .alpns(vec![ALPN_OPENUU.to_vec()])
        .transport_config(wan_quic_config().unwrap())
        .bind()
        .await
        .unwrap()
}

async fn exchange(
    host: &PeerSession,
    host_rx: &mut IncomingChannels,
    client: &PeerSession,
    client_rx: &mut IncomingChannels,
    seq: u64,
) {
    let control = pb::ControlEnvelope {
        seq,
        payload: Some(pb::control_envelope::Payload::TextCommit(
            pb::TextCommitEvent {
                window_id: 1,
                text: format!("input {seq}"),
            },
        )),
    };
    client.send_control(&control).await.unwrap();
    assert_eq!(host_rx.control_rx.recv().await, Some(control));

    // The second frame depends on the first one and uses the same window stream.
    let frame = VideoFrame {
        codec: VideoCodec::Hevc,
        flags: if seq == 2 { VIDEO_FLAG_KEYFRAME } else { 0 },
        window_id: 1,
        timestamp_us: seq * 40_000,
        width: 1280,
        height: 720,
        payload: vec![seq as u8; 8192].into(),
    };
    host.send_video_frame(&frame).await.unwrap();
    assert_eq!(client_rx.video_rx.recv().await, Some(frame));
}

#[tokio::test]
async fn relay_only_address_upgrades_without_reconnecting() {
    init_crypto();
    let mut config = ServerConfig::default();
    config.relay = Some(ServerRelay::new((Ipv4Addr::LOCALHOST, 0)));
    let server = Server::spawn(config).await.unwrap();
    let url: RelayUrl = format!("http://{}/", server.http_addr().unwrap())
        .parse()
        .unwrap();
    let host_id = DeviceIdentity::ephemeral("loopback-host").unwrap();
    let client_id = DeviceIdentity::ephemeral("loopback-client").unwrap();
    let (a, b) = tokio::join!(
        endpoint(&host_id, url.clone()),
        endpoint(&client_id, url.clone())
    );
    timeout(Duration::from_secs(10), async {
        tokio::join!(a.online(), b.online())
    })
    .await
    .expect("local relay did not become ready");

    // Supply no IP hints. The peers must discover each other over the relay.
    let target = EndpointAddr::new(a.id()).with_relay_url(url);
    let limiter = PinRateLimiter::default();
    let (host, client) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            accept_iroh_session(&a, &host_id, Some("123456"), &limiter),
            connect_via_iroh(&b, &client_id, target, "123456")
        )
    })
    .await
    .expect("OpenUU handshake via local relay");
    let (host, mut host_rx, ..) = host.unwrap();
    let (client, mut client_rx, ..) = client.unwrap();

    // Loopback can upgrade before HelloAck. Verify actual relay traffic even then.
    let initial_budget = host.relay_budget();
    let initial_mode = host.link_telemetry().mode;
    if initial_mode == LinkMode::WanRelay {
        assert!(initial_budget.max_bitrate_kbps > 0);
    }
    for ep in [&a, &b] {
        assert!(ep.metrics().socket.send_relay.get() > 0);
    }
    timeout(
        Duration::from_secs(5),
        exchange(&host, &mut host_rx, &client, &mut client_rx, 2),
    )
    .await
    .expect("initial control and video");

    for peer in [&host, &client] {
        let mut paths = peer.iroh_connection().unwrap().paths_stream();
        timeout(
            Duration::from_secs(10),
            paths.wait_any(|p| p.is_ip() && p.is_selected()),
        )
        .await
        .expect("no direct upgrade")
        .expect("connection closed during upgrade");
        assert_eq!(peer.link_telemetry().mode, LinkMode::Lan);
    }
    assert!(b.metrics().socket.holepunch_attempts.get() > 0);
    assert_eq!(host.relay_budget(), RelayBudget::default());

    // Shut down the only relay and exercise the original session again.
    timeout(Duration::from_secs(5), server.shutdown())
        .await
        .expect("local relay shutdown")
        .unwrap();
    let sent = a.metrics().socket.send_ipv4.get();
    timeout(
        Duration::from_secs(5),
        exchange(&host, &mut host_rx, &client, &mut client_rx, 3),
    )
    .await
    .expect("direct control and video after relay shutdown");
    assert!(a.metrics().socket.send_ipv4.get() >= sent + 8192);
    for ep in [&a, &b] {
        assert_eq!(ep.metrics().socket.num_conns_opened.get(), 1);
    }
    eprintln!(
        "after HelloAck: {initial_mode:?} ({initial_budget:?}), after relay shutdown: {:?} ({:?})",
        host.link_telemetry().mode,
        host.relay_budget()
    );
    host.close();
    client.close();
    tokio::join!(a.close(), b.close());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UdpBlock {
    BothWays,
    HostToClient,
}

// The host (v4) and client (v6) bind different loopback families so they can
// only reach each other via the relay or this pair of simulated NAT mappings.
// Opening the gate changes no advertised address, so iroh cannot rediscover
// the path from an address-change notification.
async fn udp_gate(
    v4: UdpSocket,
    v6: UdpSocket,
    block: UdpBlock,
    observed: oneshot::Sender<()>,
    mut open: oneshot::Receiver<()>,
) {
    let (mut a, mut b) = (vec![0; 65535], vec![0; 65535]);
    let mut passing = false;
    let mut dropped_from_host = false;
    let mut forwarded_to_host = false;
    let mut observed = Some(observed);
    loop {
        tokio::select! {
            result = &mut open, if !passing => {
                if result.is_err() { return; }
                passing = true;
            }
            n = v4.recv(&mut a) => {
                let n = n.unwrap();
                if passing {
                    v6.send(&a[..n]).await.unwrap();
                } else {
                    dropped_from_host = true;
                }
            }
            n = v6.recv(&mut b) => {
                let n = n.unwrap();
                if passing || block == UdpBlock::HostToClient {
                    v4.send(&b[..n]).await.unwrap();
                    forwarded_to_host = true;
                }
            }
        }
        if !passing && dropped_from_host && forwarded_to_host {
            if let Some(tx) = observed.take() {
                tx.send(()).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn blocked_udp_retries_without_hello_then_upgrades_the_original_session() {
    exercise_udp_recovery(UdpBlock::BothWays).await;
}

#[tokio::test]
async fn one_way_udp_relay_handshake_streams_then_upgrades_the_original_session() {
    exercise_udp_recovery(UdpBlock::HostToClient).await;
}

async fn exercise_udp_recovery(block: UdpBlock) {
    init_crypto();
    let mut config = ServerConfig::default();
    config.relay = Some(ServerRelay::new((Ipv4Addr::LOCALHOST, 0)));
    let server = Server::spawn(config).await.unwrap();
    let url: RelayUrl = format!("http://{}/", server.http_addr().unwrap())
        .parse()
        .unwrap();
    let host_id = DeviceIdentity::ephemeral("retry-host").unwrap();
    let client_id = DeviceIdentity::ephemeral("retry-client").unwrap();
    let v4 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let v6 = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let (a, b) = tokio::join!(
        bind_endpoint(
            &host_id,
            url.clone(),
            Ipv4Addr::LOCALHOST.into(),
            Some(v6.local_addr().unwrap())
        ),
        bind_endpoint(
            &client_id,
            url.clone(),
            Ipv6Addr::LOCALHOST.into(),
            Some(v4.local_addr().unwrap())
        )
    );
    v4.connect(a.bound_sockets()[0]).await.unwrap();
    v6.connect(b.bound_sockets()[0]).await.unwrap();
    let (open, gate) = oneshot::channel();
    let (observed, mut one_way) = oneshot::channel();
    let worker = tokio::spawn(udp_gate(v4, v6, block, observed, gate));
    let limiter = PinRateLimiter::default();
    // Start with just the relay. The peers still exchange their UDP candidates
    // on this connection, even when the direct route only works upstream.
    let target = EndpointAddr::new(a.id()).with_relay_url(url);
    let (host, client) = timeout(Duration::from_secs(10), async {
        tokio::join!(a.online(), b.online());
        tokio::join!(
            accept_iroh_session(&a, &host_id, Some("123456"), &limiter),
            connect_via_iroh(&b, &client_id, target, "123456")
        )
    })
    .await
    .expect("paired session over loopback relay");
    let (host, mut host_rx, ..) = host.unwrap();
    let (client, mut client_rx, ..) = client.unwrap();
    let peers = [&host, &client];
    let ids = peers.map(|peer| peer.iroh_connection().unwrap().stable_id());
    let key = b.id().to_string();
    // A normal Hello would either record a failure or clear this counter.
    assert_eq!(limiter.record_failure(&key).0, 1);
    let mut open = Some(open);
    for round in 0..2 {
        for peer in peers {
            assert_eq!(peer.link_telemetry().mode, LinkMode::WanRelay);
        }
        timeout(
            Duration::from_secs(3),
            exchange(&host, &mut host_rx, &client, &mut client_rx, 2 + round),
        )
        .await
        .expect("original relay must still carry control and video");

        if round == 0 && block == UdpBlock::HostToClient {
            // Verify real upstream traffic and dropped downstream traffic.
            // Exchange a dependent frame with the gate still asymmetric, then
            // open it for the first automatic retry instead of the second.
            timeout(Duration::from_secs(3), &mut one_way)
                .await
                .expect("expected probes in both directions")
                .expect("UDP gate stopped early");
            continue;
        }

        // No explicit probe here. Only the paired client's production retry
        // task can create these extra connections, well before the 60s check.
        let incoming = timeout(Duration::from_secs(14), a.accept())
            .await
            .expect("missing automatic traversal retry")
            .expect("host endpoint closed");
        let attempts = b.metrics().socket.holepunch_attempts.get();
        assert!(attempts > 0);
        if round == 1 {
            open.take().unwrap().send(()).unwrap();
        }
        let result = timeout(
            Duration::from_secs(6),
            accept_iroh_incoming_handshake(incoming, &host_id, Some("123456"), &limiter),
        )
        .await
        .expect("probe should release the host handshake slot");
        assert!(matches!(result, Err(OpenUUError::PreHandshakeClosed(_))));
        assert!(b.metrics().socket.holepunch_attempts.get() > attempts);
    }
    assert_eq!(limiter.record_failure(&key).0, 2);
    for (peer, id) in peers.into_iter().zip(ids) {
        let conn = peer.iroh_connection().unwrap();
        assert_eq!(conn.stable_id(), id);
        let mut paths = conn.paths_stream();
        timeout(
            Duration::from_secs(5),
            paths.wait_any(|p| p.is_ip() && p.is_selected()),
        )
        .await
        .expect("no direct path after opening UDP")
        .expect("session closed during path upgrade");
    }
    assert_eq!(host.relay_budget(), RelayBudget::default());
    if block == UdpBlock::BothWays {
        // Leave the relay available beyond the next (12 s) retry interval.
        // A direct path must not keep creating auxiliary connections.
        assert!(timeout(Duration::from_secs(14), a.accept()).await.is_err());
    }
    timeout(Duration::from_secs(5), server.shutdown())
        .await
        .expect("local relay shutdown")
        .unwrap();
    let sent = a.metrics().socket.send_ipv4.get();
    timeout(
        Duration::from_secs(5),
        exchange(&host, &mut host_rx, &client, &mut client_rx, 4),
    )
    .await
    .expect("the original session should work without the relay");
    assert!(a.metrics().socket.send_ipv4.get() >= sent + 8192);
    host.close();
    client.close();
    tokio::join!(a.close(), b.close());
    worker.abort();
}
