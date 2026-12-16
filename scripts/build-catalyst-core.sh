#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
export PATH="$HOME/.cargo/bin:$PATH"
export PATH="$(dirname "$(rustup which rustc)"):$PATH"
export IPHONEOS_DEPLOYMENT_TARGET=17.0

# Avoid passing unrelated signing credentials from .env.local to Cargo.
if [[ -f .env.local ]]; then
  CHAMEYE_DEFAULT_RELAY_TOKEN="$(
    # shellcheck disable=SC1091
    . ./.env.local
    printf '%s' "${CHAMEYE_DEFAULT_RELAY_TOKEN:-}"
  )"
  export CHAMEYE_DEFAULT_RELAY_TOKEN
fi

targets=(aarch64-apple-ios-macabi x86_64-apple-ios-macabi)
rustup target add "${targets[@]}"
# rust-objcopy needs the toolchain's libLLVM when using Cargo without a rustup shim.
DYLD_FALLBACK_LIBRARY_PATH="$(rustc --print sysroot)/lib${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}" \
cargo build --locked --release -p openuu-core --target-dir "$ROOT_DIR/target" \
  --target "${targets[0]}" --target "${targets[1]}"

libraries=()
for target in "${targets[@]}"; do
  lib="$ROOT_DIR/target/$target/release/libopenuu_core.a"
  # A simulator or native macOS archive can have the same CPU architecture.
  member="$(xcrun ar -t "$lib" | awk '/^openuu_core.*\.o$/ && !found {print; found=1}')"
  if [[ -z "$member" ]] || ! xcrun otool -lv "$lib($member)" | awk '
    $1 == "platform" && $2 == "MACCATALYST" { catalyst = 1 }
    $1 == "minos" && $2 == "17.0" { version = 1 }
    END { exit !(catalyst && version) }
  '; then
    echo "Expected a Mac Catalyst 17.0 object in $lib" >&2
    exit 1
  fi
  libraries+=("$lib")
done

mkdir -p "$ROOT_DIR/target/release"
output="$ROOT_DIR/target/release/libopenuu_core-maccatalyst.a"
stage="$(mktemp "$ROOT_DIR/target/release/catalyst.XXXXXX")"
trap 'if [[ -f "$stage" ]]; then unlink "$stage"; fi' EXIT
xcrun lipo -create "${libraries[@]}" -output "$stage"
for arch in arm64 x86_64; do
  xcrun lipo "$stage" -verify_arch "$arch"
done
mv "$stage" "$output"
xcrun lipo -info "$output"
