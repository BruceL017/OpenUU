#!/usr/bin/env bash
# Native Linux/arm64 binaries for Docker Desktop on Apple Silicon.
set -euo pipefail
cd "$(dirname "$0")/../.."
lab="$PWD/target/hs-lab"
mkdir -p "$lab"
test "$(docker info --format '{{.Architecture}}')" = aarch64 || {
  echo 'Use an arm64 Docker engine' >&2
  exit 1
}
fetch() {
  local file="$lab/$1" url="$2" digest="$3"
  if [ ! -f "$file" ]; then
    curl --fail --location --retry 3 -o "$file.tmp" "$url"
    mv "$file.tmp" "$file"
  fi
  printf '%s  %s\n' "$digest" "$file" | shasum -a 256 --check
}
fetch headscale https://github.com/juanfont/headscale/releases/download/v0.29.8/headscale_0.29.8_linux_arm64 \
  0b02e6f23e0fc3cbe679f9fd3abf9933f6c579e1cb7fca94e2d921d15948b755
fetch go.tgz https://go.dev/dl/go1.27.4.linux-arm64.tar.gz \
  3392582988a273a87ab5043ee1b2c9c17a2c3c00580bf9326c47a2e0aaaeac92
chmod +x "$lab/headscale"
docker build -t openuu-nat-router:local - <<'DOCKER'
FROM alpine:3.24
RUN apk add --no-cache iproute2 iptables
DOCKER
COPYFILE_DISABLE=1 tar -cf - Cargo.toml Cargo.lock proto crates/openuu-{core,cli,coord} tools/nat-lab/*.rs deploy/headscale |
  docker run --rm -i -v "$lab:/out" -w /src rust:1.100-slim-bookworm sh -ec '
    tar -xf -
    tar -C /usr/local -xzf /out/go.tgz
    export PATH="/usr/local/go/bin:$PATH"
    (cd deploy/headscale && go test . && CGO_ENABLED=0 go build -o /out/enroll .)
    cargo build --locked -p openuu-core --features embedded-tsnet --example nat-peer
    cp target/debug/examples/nat-peer /out/peer'
