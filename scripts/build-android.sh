#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH"
export JAVA_HOME="${JAVA_HOME:-/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home}"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"

NDK_VERSION="${ANDROID_NDK_VERSION:-28.2.13676358}"
NDK_DIR="$ANDROID_HOME/ndk/$NDK_VERSION"
TOOLCHAIN_BIN="$NDK_DIR/toolchains/llvm/prebuilt/darwin-x86_64/bin"
GRADLE_BIN="${GRADLE_BIN:-$HOME/.gradle/wrapper/dists/gradle-8.14-all/c2qonpi39x1mddn7hk5gh9iqj/gradle-8.14/bin/gradle}"

if [ -f "$ROOT_DIR/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  . "$ROOT_DIR/.env.local"
  set +a
fi

ALL_ABIS=false
FORCE_DEBUG=false
PLAY=false
for arg in "$@"; do
  case "$arg" in
    --play)
      PLAY=true
      ;;
    --all-abis)
      ALL_ABIS=true
      ;;
    --debug)
      FORCE_DEBUG=true
      ;;
    *)
      echo "Unknown build flag: $arg. Expected --play, --debug or --all-abis." >&2
      exit 2
      ;;
  esac
done

if [ "$PLAY" = true ]; then
  if [ "$FORCE_DEBUG" = true ]; then
    echo "ERROR: --play requires a release signature, not --debug" >&2
    exit 1
  fi
  : "${OPENUU_ANDROID_KEYSTORE:?Missing Android release keystore}"
  : "${OPENUU_ANDROID_STORE_PASS:?Missing Android release keystore password}"
  test -f "$OPENUU_ANDROID_KEYSTORE" || { echo "Android keystore unavailable" >&2; exit 1; }
  ABIS=("arm64-v8a" "x86_64")
  export OPENUU_STUN_MODE=self-hosted
  # Ensure rust-objcopy can load libLLVM on macOS when stripping build scripts.
  if [ "$(uname -s)" = Darwin ] && [ -f "$(rustc --print sysroot)/lib/libLLVM.dylib" ]; then
    export DYLD_FALLBACK_LIBRARY_PATH="$(rustc --print sysroot)/lib:${DYLD_FALLBACK_LIBRARY_PATH:-$HOME/lib:/usr/local/lib:/usr/lib}"
  fi
elif [ -n "${ANDROID_ABIS:-}" ]; then
  IFS=',' read -r -a ABIS <<< "$ANDROID_ABIS"
elif [ "$ALL_ABIS" = true ]; then
  ABIS=("arm64-v8a" "x86_64")
else
  ABIS=("arm64-v8a" "x86_64")
fi

if [ ! -d "$TOOLCHAIN_BIN" ]; then
  echo "ERROR: Android NDK toolchain not found at $TOOLCHAIN_BIN" >&2
  exit 1
fi

if [ ! -x "$GRADLE_BIN" ]; then
  if command -v gradle >/dev/null 2>&1; then
    GRADLE_BIN="$(command -v gradle)"
  else
    echo "ERROR: Gradle binary not found at $GRADLE_BIN" >&2
    exit 1
  fi
fi

# Configure NDK clang / llvm-ar for Cargo & cc-rs / ring (API 26)
export CC_aarch64_linux_android="$TOOLCHAIN_BIN/aarch64-linux-android26-clang"
export CXX_aarch64_linux_android="$TOOLCHAIN_BIN/aarch64-linux-android26-clang++"
export AR_aarch64_linux_android="$TOOLCHAIN_BIN/llvm-ar"
export RANLIB_aarch64_linux_android="$TOOLCHAIN_BIN/llvm-ranlib"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TOOLCHAIN_BIN/aarch64-linux-android26-clang"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_AR="$TOOLCHAIN_BIN/llvm-ar"

export CC_x86_64_linux_android="$TOOLCHAIN_BIN/x86_64-linux-android26-clang"
export CXX_x86_64_linux_android="$TOOLCHAIN_BIN/x86_64-linux-android26-clang++"
export AR_x86_64_linux_android="$TOOLCHAIN_BIN/llvm-ar"
export RANLIB_x86_64_linux_android="$TOOLCHAIN_BIN/llvm-ranlib"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$TOOLCHAIN_BIN/x86_64-linux-android26-clang"
export CARGO_TARGET_X86_64_LINUX_ANDROID_AR="$TOOLCHAIN_BIN/llvm-ar"

export PATH="$TOOLCHAIN_BIN:$PATH"

JNI_STATIC_ROOT="$ROOT_DIR/apps/android/app/src/main/jniLibs-static"
if [ "$PLAY" = true ]; then
  JNI_STATIC_ROOT="$ROOT_DIR/apps/android/app/build/play-core"
fi
mkdir -p "$JNI_STATIC_ROOT"

ABI_CSV=""
echo "==> 1/3 Building openuu-core (Rust release staticlib) for ABIs: ${ABIS[*]} ..."
for abi in "${ABIS[@]}"; do
  case "$abi" in
    arm64-v8a)
      TRIPLE="aarch64-linux-android"
      ;;
    x86_64)
      TRIPLE="x86_64-linux-android"
      ;;
    *)
      echo "ERROR: Unsupported Android ABI: $abi (supported: arm64-v8a, x86_64)" >&2
      exit 1
      ;;
  esac

  echo "    -> cargo build -p openuu-core --release --target $TRIPLE"
  if [ "$PLAY" = true ]; then
    cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p openuu-core --release --target "$TRIPLE" --features google-play
  else
    cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p openuu-core --release --target "$TRIPLE"
  fi

  SRC_LIB="$ROOT_DIR/target/$TRIPLE/release/libopenuu_core.a"
  if [ ! -f "$SRC_LIB" ]; then
    echo "ERROR: Expected staticlib not found: $SRC_LIB" >&2
    exit 1
  fi

  mkdir -p "$JNI_STATIC_ROOT/$abi"
  cp "$SRC_LIB" "$JNI_STATIC_ROOT/$abi/libopenuu_core.a"
  echo "    -> Copied $SRC_LIB -> $JNI_STATIC_ROOT/$abi/libopenuu_core.a"

  if [ -z "$ABI_CSV" ]; then
    ABI_CSV="$abi"
  else
    ABI_CSV="$ABI_CSV,$abi"
  fi
done

USE_RELEASE_SIGNING=false
if [ "$FORCE_DEBUG" != true ] && [ -n "${OPENUU_ANDROID_KEYSTORE:-}" ] && [ -f "$OPENUU_ANDROID_KEYSTORE" ]; then
  USE_RELEASE_SIGNING=true
fi

BUILD_TOOLS_DIR="$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -n 1 || true)"
APKSIGNER_BIN="${BUILD_TOOLS_DIR:+$BUILD_TOOLS_DIR/apksigner}"
ZIPALIGN_BIN="${BUILD_TOOLS_DIR:+$BUILD_TOOLS_DIR/zipalign}"

if [ ! -f "$ROOT_DIR/apps/android/local.properties" ]; then
  cat > "$ROOT_DIR/apps/android/local.properties" << EOF
sdk.dir=$ANDROID_HOME
EOF
fi

if [ "$PLAY" = true ]; then
  VERSION="$(cat "$ROOT_DIR/VERSION")"
  OUT="$ROOT_DIR/build/play-$VERSION"
  mkdir -p "$OUT"
  STAGE="$(mktemp -d "$OUT/.sign-XXXXXX")"
  trap 'rm -rf "$STAGE"' EXIT
  KEY_ALIAS="${OPENUU_ANDROID_KEY_ALIAS:-openuu-release}"
  export OPENUU_ANDROID_KEY_PASS="${OPENUU_ANDROID_KEY_PASS:-$OPENUU_ANDROID_STORE_PASS}"
  export OPENUU_ANDROID_STORE_PASS
  echo "==> 2/3 Building Play AAB and local QA APK (ABIs: $ABI_CSV)..."
  "$GRADLE_BIN" --no-daemon -p "$ROOT_DIR/apps/android" \
    -PopenuuAbis="$ABI_CSV" -PopenuuPlay=true :app:bundleRelease :app:assembleRelease
  OUTPUTS="$ROOT_DIR/apps/android/app/build/outputs"
  AAB="OpenUU-v$VERSION-Play.aab"
  APK="OpenUU-v$VERSION-Play-QA.apk"
  echo "==> 3/3 Signing and verifying the bundle and QA APK locally..."
  "$JAVA_HOME/bin/jarsigner" -keystore "$OPENUU_ANDROID_KEYSTORE" \
    -storepass:env OPENUU_ANDROID_STORE_PASS -keypass:env OPENUU_ANDROID_KEY_PASS \
    -signedjar "$STAGE/$AAB" "$OUTPUTS/bundle/release/app-release.aab" "$KEY_ALIAS"
  "$JAVA_HOME/bin/jarsigner" -J-Duser.language=en -verify "$STAGE/$AAB" > "$STAGE/verify.txt"
  grep -q 'jar verified' "$STAGE/verify.txt"
  "$ZIPALIGN_BIN" -P 16 -f 4 "$OUTPUTS/apk/release/app-release-unsigned.apk" "$STAGE/aligned.apk"
  "$APKSIGNER_BIN" sign --ks "$OPENUU_ANDROID_KEYSTORE" --ks-key-alias "$KEY_ALIAS" \
    --ks-pass env:OPENUU_ANDROID_STORE_PASS --key-pass env:OPENUU_ANDROID_KEY_PASS \
    --v4-signing-enabled false --out "$STAGE/$APK" "$STAGE/aligned.apk"
  "$APKSIGNER_BIN" verify "$STAGE/$APK"
  "$ZIPALIGN_BIN" -c -P 16 4 "$STAGE/$APK"
  "$BUILD_TOOLS_DIR/aapt" dump permissions "$STAGE/$APK" > "$STAGE/permissions.txt"
  if grep -Eq 'android.permission.(QUERY_ALL_PACKAGES|REQUEST_INSTALL_PACKAGES|RECORD_AUDIO|FOREGROUND_SERVICE|POST_NOTIFICATIONS)' "$STAGE/permissions.txt"; then
    echo "Unexpected host or installer permissions in Play build" >&2
    exit 1
  fi
  cp "$OUTPUTS/mapping/release/mapping.txt" "$OUT/mapping.txt"
  mv "$STAGE/$AAB" "$STAGE/$APK" "$OUT/"
  (cd "$OUT" && shasum -a 256 "$AAB" "$APK" > SHA256SUMS.txt)
  echo "==> Play bundle: $OUT/$AAB"
  exit 0
fi

echo "==> 2/3 Building Android APK via Gradle (ABIs: $ABI_CSV, release_signing=$USE_RELEASE_SIGNING)..."

APK_DST="$ROOT_DIR/build/OpenUU-Android.apk"
mkdir -p "$ROOT_DIR/build"

if [ "$USE_RELEASE_SIGNING" = true ]; then
  if [ -z "$APKSIGNER_BIN" ] || [ ! -x "$APKSIGNER_BIN" ] || [ -z "$ZIPALIGN_BIN" ] || [ ! -x "$ZIPALIGN_BIN" ]; then
    echo "ERROR: Android build-tools (apksigner/zipalign) not found under $ANDROID_HOME/build-tools" >&2
    exit 1
  fi

  "$GRADLE_BIN" \
    --no-daemon \
    -p "$ROOT_DIR/apps/android" \
    -PopenuuPlay=false \
    -PopenuuAbis="$ABI_CSV" \
    assembleRelease

  APK_UNSIGNED="$ROOT_DIR/apps/android/app/build/outputs/apk/release/app-release-unsigned.apk"
  if [ ! -f "$APK_UNSIGNED" ]; then
    echo "ERROR: Expected unsigned release APK not found at $APK_UNSIGNED" >&2
    exit 1
  fi

  echo "==> 3/3 Aligning & signing Release APK -> $APK_DST ..."
  APK_ALIGNED="$(mktemp "/tmp/openuu-android-aligned.XXXXXX.apk")"
  trap 'rm -f "$APK_ALIGNED" "${APK_DST}.idsig"' EXIT
  "$ZIPALIGN_BIN" -f -p 4 "$APK_UNSIGNED" "$APK_ALIGNED"

  KEY_ALIAS="${OPENUU_ANDROID_KEY_ALIAS:-openuu-release}"
  STORE_PASS="${OPENUU_ANDROID_STORE_PASS:?OPENUU_ANDROID_STORE_PASS is required for release signing}"
  KEY_PASS="${OPENUU_ANDROID_KEY_PASS:-$STORE_PASS}"

  if [ -n "${OPENUU_ANDROID_LINEAGE:-}" ] && [ -f "$OPENUU_ANDROID_LINEAGE" ] \
    && [ -n "${OPENUU_ANDROID_LEGACY_KEYSTORE:-}" ] && [ -f "$OPENUU_ANDROID_LEGACY_KEYSTORE" ]; then
    echo "    -> Signing with APK Signature Scheme v1/v2/v3 + key rotation lineage (min-sdk=28)"
    "$APKSIGNER_BIN" sign \
      --v1-signing-enabled true \
      --v2-signing-enabled true \
      --v3-signing-enabled true \
      --v4-signing-enabled false \
      --rotation-min-sdk-version 28 \
      --lineage "$OPENUU_ANDROID_LINEAGE" \
      --ks "$OPENUU_ANDROID_LEGACY_KEYSTORE" \
      --ks-key-alias "${OPENUU_ANDROID_LEGACY_KEY_ALIAS:-androiddebugkey}" \
      --ks-pass "pass:${OPENUU_ANDROID_LEGACY_STORE_PASS:-android}" \
      --key-pass "pass:${OPENUU_ANDROID_LEGACY_KEY_PASS:-android}" \
      --next-signer \
      --ks "$OPENUU_ANDROID_KEYSTORE" \
      --ks-key-alias "$KEY_ALIAS" \
      --ks-pass "pass:$STORE_PASS" \
      --key-pass "pass:$KEY_PASS" \
      --out "$APK_DST" \
      "$APK_ALIGNED"
  else
    echo "    -> Signing with APK Signature Scheme v1/v2/v3 (release keystore only)"
    "$APKSIGNER_BIN" sign \
      --v1-signing-enabled true \
      --v2-signing-enabled true \
      --v3-signing-enabled true \
      --v4-signing-enabled false \
      --ks "$OPENUU_ANDROID_KEYSTORE" \
      --ks-key-alias "$KEY_ALIAS" \
      --ks-pass "pass:$STORE_PASS" \
      --key-pass "pass:$KEY_PASS" \
      --out "$APK_DST" \
      "$APK_ALIGNED"
  fi

  "$APKSIGNER_BIN" verify --print-certs "$APK_DST"
else
  echo "    -> Note: OPENUU_ANDROID_KEYSTORE not configured (or --debug passed); building debug-signed APK."
  "$GRADLE_BIN" \
    --no-daemon \
    -p "$ROOT_DIR/apps/android" \
    -PopenuuPlay=false \
    -PopenuuAbis="$ABI_CSV" \
    assembleDebug

  APK_SRC="$ROOT_DIR/apps/android/app/build/outputs/apk/debug/app-debug.apk"
  if [ ! -f "$APK_SRC" ]; then
    echo "ERROR: Expected APK not found at $APK_SRC" >&2
    exit 1
  fi

  echo "==> 3/3 Copying debug APK to $APK_DST ..."
  cp "$APK_SRC" "$APK_DST"
fi

ls -lh "$APK_DST"
echo "==> Done! Android APK ready at $APK_DST"
