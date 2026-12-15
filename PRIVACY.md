# Privacy Policy

**Last updated:** 2026-12-14

OpenUU is a free, open-source remote desktop and single-app window streaming tool licensed under the [MIT License](./LICENSE).

## Core Principle

**This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.**

OpenUU does **not** require user accounts, does **not** collect analytics or telemetry, and does **not** contain advertising or third-party tracking SDKs.

## Network Communications

OpenUU only establishes network connections when explicitly used or configured by the user:

1. **Direct LAN & P2P Connections**: When connecting to a host device, OpenUU attempts direct LAN QUIC, IPv6, or STUN/UDP hole-punching (WebRTC P2P in the browser) between your devices. STUN probes can reach OpenUU (`openuu-relay.1kb.ren:3478`), Bilibili, Cloudflare, Metered, Douyu and sipgate, including when you configure a custom relay. Each responding server sees the probe's source IP address and UDP port. These probes carry no screen or input data. All session media, input, clipboard, and file transfers are encrypted end-to-end (TLS 1.3 with Ed25519 channel-bound authentication / WebRTC DTLS).
2. **Signaling & Relay Nodes (Optional / Self-Hostable)**: When connecting over the internet using a 9-digit device code, OpenUU communicates with the configured coordination and relay nodes (by default the public OpenUU nodes at `openuu.1kb.ren` and standard `iroh` relay infrastructure) solely to exchange encrypted connection metadata and relay end-to-end encrypted traffic when direct P2P is unavailable. Users may replace these with their own self-hosted coordination and relay servers at any time (see [`deploy/README.md`](./deploy/README.md)).
3. **Update Checks**: When the user checks for updates or enables update checks in Settings, OpenUU queries release metadata from the OpenUU release mirror (`openuu.1kb.ren/v1/latest-release`) or GitHub Releases (`github.com/onekb/OpenUU/releases`). No personally identifiable information is sent.

### Optional physical adapter access on macOS and Windows

The **Allow direct P2P over physical adapters** setting is off by default. When enabled, native IPv4 probes and peer connections may travel outside a local VPN or proxy. STUN providers and remote peers may see your real public IP and UDP port. If the system supplies a synthetic Fake-IP for `stun.cloudflare.com`, OpenUU may ask Cloudflare DNS over HTTPS for that public hostname only. This lookup contains no device code, peer address, credentials or private relay name. Builds limited to OpenUU's own STUN server skip it. To return all native connections to system routing, turn the option off, save and restart OpenUU and any Windows background service.

## Local Data Storage

Configuration preferences, trusted-device public keys, and local diagnostic logs are stored strictly on your local device and are never uploaded automatically.

## Contact

If you have any privacy or security questions, please open an issue at [https://github.com/onekb/OpenUU/issues](https://github.com/onekb/OpenUU/issues).
