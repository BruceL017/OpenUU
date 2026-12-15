#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
shared=apps/macos/Sources/OpenUUApp/Shared
mkdir -p target
swiftc -swift-version 6 -parse-as-library "$shared"/{SessionLink,Localization}.swift \
  "$shared"/L10n/*.swift apps/macos/Tests/SessionLinkTests.swift -o target/test-session-link
target/test-session-link
