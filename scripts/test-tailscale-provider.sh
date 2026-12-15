#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
arch="$(uname -m)"
mkdir -p target
swiftc -swift-version 6 -parse-as-library apps/macos/Sources/OpenUUApp/Shared/TailscaleProvider.swift \
  apps/macos/Tests/TailscaleProviderTests.swift -o target/test-tailscale-provider
target/test-tailscale-provider "build/plugins/tailscale-$arch.json" "build/plugins/OpenUU-Tailscale-$arch" "$@"
