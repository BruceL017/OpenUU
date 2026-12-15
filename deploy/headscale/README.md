# Managed enrollment for OpenUU

This experiment targets a small, privately managed group. Use a dedicated Headscale network and restrict peer access to intended OpenUU hosts and UDP ports. Membership exposes peer metadata to other authorized nodes. Do not put unrelated customer accounts on the same unrestricted network. The Docker lab configuration is disposable and has no tenant isolation.

## Operator setup

1. Operate [Headscale 0.29.8](https://github.com/juanfont/headscale/releases/tag/v0.29.8) at an HTTPS origin such as `https://hs.example.org`, with a trusted certificate, IPv4 allocation in `100.64.0.0/10`, working DERP and STUN. The lab uses TCP 443 and UDP 3478. Keep the CLI socket private. Run `headscale configtest`, create a dedicated user with `headscale users create openuu` and record its numeric ID.
2. Collect each device's **public** OpenUU `endpoint_id` from verified inventory (also returned by `openuu_get_identity_json` or present in a host ticket). Put one lowercase 64-character hex ID per line in an administrator-controlled allowlist. A nine-digit code alone does not establish device ownership. Never copy identity files or private keys. Approve both sides before launching the app.
3. Build the broker in this directory. Run it with access to the local Headscale CLI, its config and socket. Limit access to its TLS key. The broker can issue credentials, so restrict its exposure and disable request/response body logging. Use a dedicated certificate valid for the same hostname. Example with placeholder paths and user ID:

```sh
go test .
go build -o enroll .
HEADSCALE_CONFIG=/etc/headscale/config.yaml HEADSCALE_USER_ID=1 \
ALLOWLIST=/etc/openuu/approved-endpoints \
TLS_CERT=/etc/openuu/fullchain.pem TLS_KEY=/etc/openuu/privkey.pem ./enroll
```

4. Allow HTTPS on TCP 9443 for enrollment. Allow the actual host's UDP port *inside* the tailnet (default 39481). Prefer publicly trusted TLS on macOS. The Linux test lab explicitly trusts its ephemeral CA in both Rust and Go.
5. From the repo root, build the native experimental macOS app with `OPENUU_HEADSCALE_URL=https://hs.example.org MACOS_ARCH=tsnet ./scripts/build-macos.sh`. Only the public control origin goes in the app. For a prebuilt experimental app without a default server, quit other OpenUU instances and run:

```sh
OPENUU_HEADSCALE_URL=https://hs.example.org ./build/OpenUU-tsnet.app/Contents/MacOS/OpenUU
```

## Connection and lifecycle

On startup, the runtime starts a userspace tsnet node. The broker checks the endpoint allowlist, supplies a one-minute nonce and verifies an Ed25519 signature bound to the endpoint, nonce and protocol. It consumes the challenge and returns a single-use key valid for two minutes. Issuance is limited to once per minute per endpoint. Node state is stored under the app config's `tsnet` directory, scoped by origin and identity. Keep this directory private. No Tailscale app, OS tunnel or user sign-in is needed.

Enable hosting and connect normally with a device code or ticket and the OpenUU access password. The existing code lookup must still deliver a ticket with a host port, endpoint ID and certificate fingerprint. OpenUU looks up the derived hostname in the private peer map, pins the host certificate and races the transport with Iroh and available direct paths. Only the winning transport performs the OpenUU handshake. The browser and separate network diagnostic tool do not participate. Path status can lag by a polling interval and uses the relay profile when uncertain.

Removing an endpoint from the allowlist blocks new keys. Also expire or delete the corresponding node in Headscale to revoke existing membership. To provision a replacement, remove stale entries in Headscale, verify the new public ID and start with fresh scoped state. If initial enrollment fails, fix connectivity or approval and restart after the cooldown. Set `OPENUU_HEADSCALE_URL` to an empty string and unset `OPENUU_TSNET_DIR` at launch to disable both managed and manual paths. Standard release builds exclude the experiment.

[Reproduce the isolated comparison](../../tools/nat-lab/README.md).
