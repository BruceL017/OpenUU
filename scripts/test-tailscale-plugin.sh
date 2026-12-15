#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=14.0
export CGO_CFLAGS="-O2 -g -mmacosx-version-min=14.0"
triple="$(rustc -vV | sed -n 's/^host: //p')"
binary="$(cargo test --locked --offline --release --target "$triple" -p openuu-core \
    --lib --no-run --message-format=json-render-diagnostics |
    python3 -c 'import json,sys
print(next(m["executable"] for m in list(map(json.loads,sys.stdin)) if m.get("executable") and m["target"]["name"] == "openuu_core"))')"
"$binary" --list | grep 'plugin_tsnet_quic: test'
"$binary" --test-threads=1 ffi_smart_connect_multipath_race overlay_addresses_stay public_quic_keeps tailscale:: loopback_quic_handshake_control_and_video wrong_pin_delivers_unified_auth_error ffi_mouse_event_loopback
cargo build --locked --offline --release --target "$triple" -p openuu-coord
export OPENUU_TEST_COORD_BIN="$(dirname "$(dirname "$binary")")/openuu-coord"
cd crates/openuu-core/tsnet
OPENUU_TEST_BINARY="$binary" go test -tags=ts_omit_logtail -count=1 -timeout=100s -v ./cmd/openuu-tailscale
