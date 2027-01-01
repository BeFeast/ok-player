#!/usr/bin/env bash
# Build the shared core and its JNI bridge: build-core.sh ABI...
# ABIs: armeabi-v7a (TV boxes with a 32-bit system), arm64-v8a, x86 (TV emulator).
# Needs ANDROID_NDK_HOME and the matching Rust targets.
set -euo pipefail
cd "$(dirname "$0")"
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to an Android NDK}"
[[ $# -gt 0 ]] || { echo 'Usage: build-core.sh ABI...' >&2; exit 2; }
api=28 # minSdk in app/build.gradle.kts
tools="$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build-rust}"
for abi in "$@"; do
  features=()
  case "$abi" in
    armeabi-v7a) target=armv7-linux-androideabi; clang=armv7a-linux-androideabi$api-clang ;;
    arm64-v8a) target=aarch64-linux-android; clang=aarch64-linux-android$api-clang ;;
    # The emulator check signs in at a server on loopback, which a TV must never keep.
    x86) target=i686-linux-android; clang=i686-linux-android$api-clang; features=(--features loopback-fixtures) ;;
    *) echo "Unknown ABI: $abi" >&2; exit 2 ;;
  esac
  lower="${target//-/_}"
  export "CC_$lower=$tools/$clang" "AR_$lower=$tools/llvm-ar" "CARGO_TARGET_${lower^^}_LINKER=$tools/$clang"
  cargo rustc --locked --manifest-path ../rust/Cargo.toml --target "$target" \
    --release -p okp-ffi "${features[@]}" --lib --crate-type staticlib
  products="$CARGO_TARGET_DIR/$target/release"
  # Cargo uses either a flat or nested directory for build script output.
  shopt -s nullglob
  headers=("$products"/build/okp-ffi-*/out/okp_core.h "$products"/build/okp-ffi/*/out/okp_core.h)
  shopt -u nullglob
  if (( ${#headers[@]} == 0 )); then
    echo "Could not find the generated okp_core.h for $abi" >&2
    exit 1
  fi
  header="$(ls -t -- "${headers[@]}" | sed -n 1p)"
  mkdir -p "app/src/main/jniLibs/$abi"
  library="app/src/main/jniLibs/$abi/libokplayer.so"
  "$tools/$clang" -shared -fPIC -O2 -Wall -Wextra -Werror -s -Wl,--gc-sections,--no-undefined \
    -Wl,-z,max-page-size=16384 -Wl,--exclude-libs,ALL -Wl,-soname,libokplayer.so \
    -I "$(dirname "$header")" app/src/main/cpp/bridge.c "$products/libokp_ffi.a" \
    -lm -ldl -llog -o "$library"
  printf 'Built %s (%s bytes)\n' "$library" "$(stat -c %s "$library")"
done
