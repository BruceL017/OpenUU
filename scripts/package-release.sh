#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(tr -d '[:space:]' < "$ROOT_DIR/VERSION")"
RELEASE_VERSION="${RELEASE_VERSION:-$VERSION}"
REL_DIR="$ROOT_DIR/build/release-v${RELEASE_VERSION}"

for required in \
  "$ROOT_DIR/build/OpenUU.app" \
  "$ROOT_DIR/build/OpenUU-x86_64.app" \
  "$ROOT_DIR/build/OpenUU-Android.apk" \
  "$ROOT_DIR/build/OpenUUMobile-iOS.app"
do
  if [ ! -e "$required" ]; then
    echo "ERROR: Missing build output: $required" >&2
    echo "Run build-macos.sh, ANDROID_ABIS=arm64-v8a build-android.sh, and build-ios.sh first." >&2
    exit 1
  fi
done

rm -rf "$REL_DIR"
mkdir -p "$REL_DIR"

echo "==> 1/5 Packaging OpenUU-v${RELEASE_VERSION}-macOS-arm64.dmg ..."
DMG_STAGE="$(mktemp -d "/tmp/openuu-dmg-stage.XXXXXX")"
trap 'rm -rf "$DMG_STAGE"' EXIT
ditto "$ROOT_DIR/build/OpenUU.app" "$DMG_STAGE/OpenUU.app"
ln -s /Applications "$DMG_STAGE/Applications"
hdiutil create \
  -volname "OpenUU v${RELEASE_VERSION}" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$REL_DIR/OpenUU-v${RELEASE_VERSION}-macOS-arm64.dmg"

echo "==> 2/5 Packaging OpenUU-v${RELEASE_VERSION}-macOS-x86_64.dmg ..."
rm -rf "$DMG_STAGE"/*
ditto "$ROOT_DIR/build/OpenUU-x86_64.app" "$DMG_STAGE/OpenUU.app"
ln -s /Applications "$DMG_STAGE/Applications"
hdiutil create \
  -volname "OpenUU v${RELEASE_VERSION} (Intel)" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$REL_DIR/OpenUU-v${RELEASE_VERSION}-macOS-x86_64.dmg"

# Ship each helper separately, only when its digest is pinned by the matching app.
for arch in arm64 x86_64; do
  app="$ROOT_DIR/build/OpenUU.app"
  if [ "$arch" = x86_64 ]; then app="$ROOT_DIR/build/OpenUU-x86_64.app"; fi
  manifest="$app/Contents/Resources/tailscale.json"
  if [ -f "$manifest" ]; then
    helper="$ROOT_DIR/build/plugins/OpenUU-Tailscale-$arch"
    asset="OpenUU-v${RELEASE_VERSION}-Tailscale-$arch"
    codesign --verify --strict "$helper"
    lipo -verify_arch "$arch" "$helper"
    python3 - "$manifest" "$helper" "$asset" <<'PYHELPER'
import hashlib, json, pathlib, sys
manifest, binary, name = sys.argv[1:]
meta = json.loads(pathlib.Path(manifest).read_text())
if hashlib.sha256(pathlib.Path(binary).read_bytes()).hexdigest() != meta["sha256"]:
    sys.exit("Plugin digest mismatch")
if meta["url"] and not meta["url"].endswith("/" + name):
    sys.exit("Plugin download name mismatch")
PYHELPER
    cp "$helper" "$REL_DIR/$asset"
    cp "$app/Contents/Resources/Tailscale-Notices.txt" "$REL_DIR/$asset-notices.txt"
  fi
done

echo "==> 3/5 Copying OpenUU-v${RELEASE_VERSION}-Android-arm64.apk ..."
cp "$ROOT_DIR/build/OpenUU-Android.apk" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-Android-arm64.apk"

echo "==> 4/5 Packaging OpenUU-v${RELEASE_VERSION}-iOS-unsigned.ipa ..."
IPA_STAGE="$(mktemp -d "/tmp/openuu-ipa-stage.XXXXXX")"
mkdir -p "$IPA_STAGE/Payload"
ditto "$ROOT_DIR/build/OpenUUMobile-iOS.app" "$IPA_STAGE/Payload/OpenUUMobile.app"
(
  cd "$IPA_STAGE"
  ditto -c -k --sequesterRsrc --keepParent "Payload" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-iOS-unsigned.ipa"
)
rm -rf "$IPA_STAGE"

if [ -f "$ROOT_DIR/build/OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap" ]; then
  echo "==> Including OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap ..."
  cp "$ROOT_DIR/build/OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap"
elif [ -f "$ROOT_DIR/build/OpenUU-HarmonyOS-unsigned-arm64.hap" ]; then
  echo "==> Including OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap ..."
  cp "$ROOT_DIR/build/OpenUU-HarmonyOS-unsigned-arm64.hap" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-HarmonyOS-unsigned-arm64.hap"
fi

# Windows CI emits the optional helper alongside the installer, never inside it.
for suffix in .exe -notices.txt; do
  plugin="OpenUU-Tailscale-win-x64$suffix"
  if [ -f "$ROOT_DIR/build/$plugin" ]; then
    cp "$ROOT_DIR/build/$plugin" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-Tailscale-win-x64$suffix"
  fi
done

if [ -f "$ROOT_DIR/build/OpenUU-Windows-x64-Setup.exe" ]; then
  echo "==> Including OpenUU-v${RELEASE_VERSION}-Windows-x64-Setup.exe ..."
  cp "$ROOT_DIR/build/OpenUU-Windows-x64-Setup.exe" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-Windows-x64-Setup.exe"
fi

if [ -f "$ROOT_DIR/build/OpenUU-Windows-x64.zip" ]; then
  echo "==> Including OpenUU-v${RELEASE_VERSION}-Windows-x64.zip ..."
  cp "$ROOT_DIR/build/OpenUU-Windows-x64.zip" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-Windows-x64.zip"
fi

# Include native Linux packages (.deb, portable .tar.gz, .AppImage) for amd64/x86_64 and arm64
LINUX_DIR="$ROOT_DIR/build/linux"
if [ -d "$LINUX_DIR" ]; then
  for suffix in \
    "Linux-amd64.deb" \
    "Linux-arm64.deb" \
    "Linux-x86_64.tar.gz" \
    "Linux-arm64.tar.gz" \
    "Linux-x86_64.AppImage" \
    "Linux-arm64.AppImage"
  do
    exact_cand="$LINUX_DIR/OpenUU-v${RELEASE_VERSION}-${suffix}"
    canon_cand="$LINUX_DIR/OpenUU-${suffix}"
    if [ -f "$exact_cand" ]; then
      echo "==> Including OpenUU-v${RELEASE_VERSION}-${suffix} ..."
      cp "$exact_cand" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-${suffix}"
    elif [ -f "$canon_cand" ]; then
      echo "==> Including OpenUU-v${RELEASE_VERSION}-${suffix} (from OpenUU-${suffix}) ..."
      cp "$canon_cand" "$REL_DIR/OpenUU-v${RELEASE_VERSION}-${suffix}"
    fi
  done
fi

if [ -f "$ROOT_DIR/deploy/cloudflare-worker/public/web/pkg/openuu_web_bg.wasm" ]; then
  echo "==> Packaging OpenUU-v${RELEASE_VERSION}-Web-Client.zip (Static Web Client)..."
  WEB_STAGE="$(mktemp -d "/tmp/openuu-web-stage.XXXXXX")"
  mkdir -p "$WEB_STAGE/web" "$WEB_STAGE/assets"
  ditto "$ROOT_DIR/deploy/cloudflare-worker/public/web" "$WEB_STAGE/web"
  ditto "$ROOT_DIR/deploy/cloudflare-worker/public/assets" "$WEB_STAGE/assets"
  cp "$ROOT_DIR/deploy/cloudflare-worker/public/favicon.png" "$WEB_STAGE/favicon.png"
  if [ -f "$ROOT_DIR/deploy/cloudflare-worker/public/favicon.ico" ]; then
    cp "$ROOT_DIR/deploy/cloudflare-worker/public/favicon.ico" "$WEB_STAGE/favicon.ico"
  fi
  cat > "$WEB_STAGE/README.txt" << WEBEOF
OpenUU Web Client (Static Bundle — v${RELEASE_VERSION})
=============================================

Quick local preview (no npm/build tools required):
  python3 -m http.server 8080 --bind 127.0.0.1
Then open:
  http://127.0.0.1:8080/web/

Deploy on any static host (Cloudflare Workers/Pages, GitHub Pages, Nginx, Caddy):
  Serve this folder as the web root and visit /web/ over HTTPS.
  In Chrome / Edge, click "Install Desktop App" in the top bar for clean
  address-bar-free pop-out independent windows (PWA standalone mode).

Note:
  For zero-relay WebRTC P2P direct upgrade, upgrade the remote OpenUU Host to
  v${RELEASE_VERSION} or newer. Older Hosts still work over iroh-relay.
WEBEOF
  (
    cd "$WEB_STAGE"
    zip -rq "$REL_DIR/OpenUU-v${RELEASE_VERSION}-Web-Client.zip" .
  )
  rm -rf "$WEB_STAGE"
fi

echo "==> 5/5 Generating SHA256SUMS.txt ..."
(
  cd "$REL_DIR"
  shasum -a 256 OpenUU-v${RELEASE_VERSION}-* > SHA256SUMS.txt
  cat SHA256SUMS.txt
)

ls -lh "$REL_DIR"
echo "==> Release artifacts ready in $REL_DIR"
echo "==> Reminder: publish CHANGELOG.md & GitHub Release notes in BOTH English and Simplified Chinese (see AGENTS.md)."
