#!/usr/bin/env bash
# The unit tests of the macOS app: okp-ffi, okp-session, okp-mpv and okp-core on macOS, and the
# Swift package. scripts/build-macos-preview.sh runs all of them. The hosted workflow runs one stage
# per step, on whichever Mac took them (UNIT_PARTS in scripts/verify-macos-shards.py).
#
#   macos-unit-tests.sh STAGE...
#     ffi            the okp-ffi library tests with the engine linked
#     session-build  compile the tests of okp-session and okp-mpv
#     session        run them: they drive the pinned libmpv through the session and its C ABI,
#                    and directly
#     core           okp-core's macOS-only tests, the document-type generator's, and the updater's:
#                    an update that is installed when the player quits. Without gpg these are
#                    not run, which only the hosted check takes for a failure
#     swift-inputs   take what the Swift package needs from OKP_MACOS_RECEIPT, the folder with
#                    the packaged app, instead of from a build on this Mac
#     swift-build    compile the Swift package and its tests
#     swift          run them
#
# Needs OKP_MPV_PREFIX and CARGO_TARGET_DIR for the Rust stages, and OKP_MACOS_WORK, a folder
# without spaces in its path, for the Swift ones: Frameworks/ in it holds the dylibs they load.
# These tests make small videos with ffmpeg: OKP_VERIFY_FFMPEG, or else the one in PATH.
set -Eeuo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
package="$root/macos"
export MACOSX_DEPLOYMENT_TARGET=14.0
SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export SDKROOT

cargo_test() {
  cargo test --manifest-path "$root/rust/Cargo.toml" --locked --target aarch64-apple-darwin "$@"
}

with_engine() {
  DYLD_LIBRARY_PATH="${OKP_MPV_PREFIX:?Set the extracted runtime prefix}/lib" cargo_test "$@"
}

# The pinned ffmpeg has another file name, and the tests and their scripts look for `ffmpeg`.
# Only this command gets it: the app must not find an ffmpeg that the viewer's Mac may not have.
with_ffmpeg() {
  test -n "${OKP_VERIFY_FFMPEG:-}" || { "$@"; return; }
  local tools="${CARGO_TARGET_DIR:?Set the target folder}/okp-test-tools"
  mkdir -p "$tools"
  ln -sf "$OKP_VERIFY_FFMPEG" "$tools/ffmpeg"
  PATH="$tools:$PATH" "$@"
}

updater_tests() {
  cargo build --manifest-path "$root/rust/Cargo.toml" --locked --target aarch64-apple-darwin \
    -p okp-core --features signed-updates --bin okp-updater
  if test "${GITHUB_ACTIONS:-}" = true; then command -v gpg >/dev/null || brew install gnupg; fi
  local status=0
  python3 -B "$root/scripts/tests/signed-updater-macos.Tests.py" \
    "${CARGO_TARGET_DIR:?Set the target folder}/aarch64-apple-darwin/debug/okp-updater" || status=$?
  # Without gpg they test nothing and end with 75. Only the hosted check insists on them.
  if test "$status" = 75 && test "${GITHUB_ACTIONS:-}" != true; then
    echo "macos-unit-tests: NOT RUN: the updater tests need gpg. The build goes on without them." >&2
    return 0
  fi
  return "$status"
}

swift_package() {
  local action="$1" work="${OKP_MACOS_WORK:?Set the work folder of the build}"
  shift
  # The test bundle loads the same dylibs as the app, from this folder.
  swift "$action" "$@" --package-path "$package" --scratch-path "$work/swiftpm" \
    -Xlinker "-L$work/Frameworks" -Xlinker -rpath -Xlinker "$work/Frameworks"
}

swift_inputs() {
  local receipt="${OKP_MACOS_RECEIPT:?Set the folder with the packaged app}"
  local work="${OKP_MACOS_WORK:?Set the work folder of the build}"
  local unpacked="$work/unpacked"
  rm -rf "$unpacked" "$work/Frameworks"
  mkdir -p "$unpacked" "$work/Frameworks"
  (cd "$receipt" && shasum -a 256 -c SHA256SUMS.txt)
  ditto -x -k "$receipt/ok-player-macos-arm64.zip" "$unpacked"
  cp "$unpacked/OK Player.app/Contents/Frameworks/"*.dylib "$work/Frameworks/"
  # A second copy of the app would stay known to Launch Services.
  rm -rf "$unpacked"
  cp "$receipt/okp_core.h" "$package/Sources/COKPCore/okp_core.h"
  mkdir -p "$package/Sources/OKPlayerShell/Generated"
  python3 "$root/scripts/generate-macos-palette.py" "$root/brand/palette.json" \
    "$package/Sources/OKPlayerShell/Generated/Palette.swift"
}

test $# -gt 0 || { echo "usage: macos-unit-tests.sh STAGE..." >&2; exit 64; }
for stage in "$@"; do
  case "$stage" in
    ffi) with_engine --lib -p okp-ffi --features live-mpv ;;
    session-build) with_engine -p okp-session -p okp-mpv --no-run ;;
    session) with_ffmpeg with_engine -p okp-session -p okp-mpv ;;
    core) cargo_test --features signed-updates --lib -p okp-core --bin okp-updater; updater_tests ;;
    swift-inputs) swift_inputs ;;
    swift-build) swift_package build --build-tests ;;
    swift) swift_package test ;;
    *) echo "macos-unit-tests: unknown stage: $stage" >&2; exit 64 ;;
  esac
done
