#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-14.0}"
unset OPENUU_TSNET_DIR OPENUU_TEST_ADDRESS OPENUU_TEST_CONTROL
triple="$(rustc -vV | sed -n 's/^host: //p')"
binary="$(cargo test --locked --release --target "$triple" -p openuu-core \
    --features embedded-tsnet --lib --no-run --message-format=json-render-diagnostics |
    python3 -c 'import json,sys
print(next(m["executable"] for m in list(map(json.loads,sys.stdin)) if m.get("executable") and m["target"]["name"] == "openuu_core"))')"
"$binary" --list | grep 'embedded_tsnet_quic: test'
"$binary" loopback_quic_handshake_control_and_video wrong_pin_delivers_unified_auth_error
cd crates/openuu-core/tsnet
CGO_CFLAGS="${CGO_CFLAGS:--O2 -g} -mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
OPENUU_TEST_BINARY="$binary" go test -tags=ts_omit_logtail -count=1 -timeout=90s -v .
