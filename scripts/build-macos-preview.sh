#!/usr/bin/env bash
set -Eeuo pipefail
# Build with the existing Apple SDK and a caller-supplied app-local runtime.
#
#   build-macos-preview.sh        runs every unit test, builds the app and packages it
#   build-macos-preview.sh app    leaves out scripts/macos-unit-tests.sh, for a caller that
#                                 runs its stages elsewhere (the hosted workflow)
#   build-macos-preview.sh STAGE  one of the four stages of `app`, in this order; they hand
#                                 over in OKP_MACOS_WORK, which has to be set:
#     library   start the player library (Rust) and wait for the C header it generates
#     shell     start the Swift shell, which needs only that header, and finish the library
#     updater   build the updater and write the document types
#     package   finish and link the shell, assemble, sign and zip the app
#
# The Swift compiler keeps to about one core for five minutes, and the end of the library is
# a chain of single crates, so the two run side by side.
#
# Optional inputs:
#   OKP_MACOS_BUILD_NUMBER  CI run number, the second part of CFBundleVersion (default 0);
#                           a test build adds 1000000 to it
#   OKP_MACOS_MAIN_REF      the main a commit must be on not to be marked as a test build
#                           (default origin/main; fetch it first)
#   OKP_CODESIGN_IDENTITY, OKP_CODESIGN_KEYCHAIN
#                           the identity scripts/macos-signing-identity.sh import chose;
#                           without them the app is signed ad hoc
#   OKP_MACOS_JELLYFIN_HELPER
#                           optional override for the pinned distribution Keychain client
#   OKP_MACOS_WORK          folder for intermediate files, without spaces in its path
#                           (default: a temporary one that is deleted)
#   OKP_SIGNING_MODE        optional; when set it must agree with OKP_CODESIGN_IDENTITY
#
# Info.plist OKPUpdateSigningMode follows the identity that actually signs the app.
# The app offers in-app updates only when it reads `self-signed` there and finds
# Contents/MacOS/okp-updater, so a stamp that disagrees with the signature would turn
# an updatable build into "manual updates"; scripts/check-macos-update-bundle.py
# checks the finished ZIP for both.
: "${OKP_MPV_PREFIX:?Set the extracted runtime prefix}"
: "${OKP_MACOS_OUTPUT:?Set an empty output directory}"
: "${CARGO_TARGET_DIR:?Set an isolated Cargo target directory}"
case "${1:-all}" in
  all) unit_tests=true ;;
  app) unit_tests=false ;;
  library | shell | updater | package)
    unit_tests=false
    : "${OKP_MACOS_WORK:?A single stage needs the folder the stages share}" ;;
  *) echo "usage: build-macos-preview.sh [app|library|shell|updater|package]" >&2; exit 64 ;;
esac
stage="${1:-all}"
root="$(cd "$(dirname "$0")/.." && pwd)"
if test "${OKP_CODESIGN_IDENTITY:--}" = -; then signing_mode=ad-hoc; else signing_mode=self-signed; fi
if test -n "${OKP_SIGNING_MODE:-}" && test "$OKP_SIGNING_MODE" != "$signing_mode"; then
  echo "build-macos-preview: OKP_SIGNING_MODE=$OKP_SIGNING_MODE disagrees with the signing identity ($signing_mode)" >&2
  exit 1
fi
# The Info.plist stamp needs main; say so before the long build, not after it.
main_ref="${OKP_MACOS_MAIN_REF:-origin/main}"
if ! git -C "$root" rev-parse --verify --quiet "$main_ref^{commit}" >/dev/null; then
  echo "build-macos-preview: $main_ref is not in the clone; fetch main or set OKP_MACOS_MAIN_REF" >&2
  exit 1
fi
package="$root/macos"
mkdir -p "$OKP_MACOS_OUTPUT"
output="$(cd "$OKP_MACOS_OUTPUT" && pwd)"
app="$output/OK Player.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources"
if test -z "${OKP_MACOS_WORK:-}"; then
  OKP_MACOS_WORK="$(mktemp -d)"
  trap 'rm -rf -- "$OKP_MACOS_WORK"' EXIT
fi
export OKP_MACOS_WORK
work="$OKP_MACOS_WORK"
# The dylibs are prepared in a directory without spaces in its path, so SwiftPM can link
# and test against them, and copied into the bundle afterwards.
frameworks="$work/Frameworks"
mkdir -p "$frameworks"
export MACOSX_DEPLOYMENT_TARGET=14.0
SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export SDKROOT
# Rewrite install names and absolute references to @rpath and drop every rpath that
# points into a build machine. Signing comes last, because this invalidates signatures.
relocate() {
  local binary="$1" dep rpath
  while IFS= read -r dep; do
    case "$dep" in
      /System/*|/usr/lib/*|@*) ;;
      *) local name="${dep##*/}"; test -f "$frameworks/$name"
         install_name_tool -change "$dep" "@rpath/$name" "$binary" ;;
    esac
  done < <(otool -L "$binary" | tail -n +2 | awk '{print $1}')
  while IFS= read -r rpath; do
    case "$rpath" in
      @executable_path/*|@loader_path/*|/usr/lib/*|/System/*) ;;
      *) install_name_tool -delete_rpath "$rpath" "$binary" ;;
    esac
  done < <(otool -l "$binary" | awk '/cmd LC_RPATH/{p=1;next} p && /path /{print $2;p=0}')
}
release="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
swiftpm=(--package-path "$package" --scratch-path "$work/swiftpm" -Xlinker "-L$frameworks"
  -Xlinker -rpath -Xlinker @executable_path/../Frameworks)

cargo_release() {
  cargo build --manifest-path "$root/rust/Cargo.toml" --locked --release --target aarch64-apple-darwin "$@"
}

# Run a command beside the following stages, which may be other processes: its output goes to
# LOG, and its exit code to a file that appears only when it has ended.
#   background NAME LOG COMMAND...
background() {
  local name="$1" log="$2"
  shift 2
  rm -f "$work/$name.exit"
  # shellcheck disable=SC2016 # expanded by the inner shell
  nohup bash -c '
    name="$1"; shift
    "$@"
    echo $? > "$name.part" && mv "$name.part" "$name.exit"
  ' background "$work/$name" "$@" > "$log" 2>&1 < /dev/null &
  echo $! > "$work/$name.pid"
}

# Whether the process still runs. One that has ended keeps its number until its parent collects
# it, and the first process of a container may never do that.
runs() {
  local state
  kill -0 "$1" 2>/dev/null || return 1
  if [[ -r "/proc/$1/stat" ]]; then
    state="$(sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null)"
  else
    state="$(ps -o stat= -p "$1" 2>/dev/null)"
  fi
  [[ "$state" != Z* ]]
}

# Fails while the command runs. One that was killed leaves no exit code.
ended() {
  local name="$1"
  test -s "$work/$name.exit" && return 0
  runs "$(cat "$work/$name.pid")" && return 1
  sleep 1
  test -s "$work/$name.exit" || echo "killed" > "$work/$name.exit"
}

finish() {
  local name="$1" log="$2"
  until ended "$name"; do sleep 1; done
  cat "$log"
  local code
  code="$(cat "$work/$name.exit")"
  test "$code" = 0 || { echo "build-macos-preview: $name ended with $code" >&2; return 1; }
}

# Cargo names every build script it has run, with its output folder. Prints that of okp-ffi.
header_folder() {
  python3 - "$work/library.json" <<'PYTHON'
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    if not line.endswith("\n"):
        break  # still being written
    message = json.loads(line)
    if message.get("reason") == "build-script-executed" and "okp-ffi" in message["package_id"]:
        print(message["out_dir"])
PYTHON
}

library() {
  : > "$work/library.json"
  # shellcheck disable=SC2016 # expanded by the inner shell
  background library "$output/build.log" bash -c 'json="$1"; shift; exec "$@" > "$json"' library "$work/library.json" \
    cargo build --manifest-path "$root/rust/Cargo.toml" --locked --release --target aarch64-apple-darwin \
    -p okp-ffi --features live-mpv --message-format=json-render-diagnostics
  local folder=""
  while folder="$(header_folder)"; test -z "$folder"; do
    if ended library; then
      # It may have ended between the two looks.
      folder="$(header_folder)"
      test -n "$folder" || { finish library "$output/build.log" || true; return 1; }
      break
    fi
    sleep 1
  done
  # The package's two generated inputs: the C header of the FFI it links and the shell's
  # colours, which come from the shared brand palette.
  cp "$folder/okp_core.h" "$package/Sources/COKPCore/okp_core.h"
  cp "$folder/okp_core.h" "$output/okp_core.h"
  mkdir -p "$package/Sources/OKPlayerShell/Generated"
  python3 "$root/scripts/generate-macos-palette.py" "$root/brand/palette.json" \
    "$package/Sources/OKPlayerShell/Generated/Palette.swift"
}

shell() {
  # Only the module: the executable links the library, which is not there yet.
  background shell "$output/swift-build.log" swift build -c release --target OKPlayerShell "${swiftpm[@]}"
  finish library "$output/build.log"
  cp "$release/libokp_ffi.dylib" "$frameworks/"
  # The phone of the Remote Control checks pairs with these. The library has them through
  # okp-core, which depends on okp-pairing; without this the linker would only name symbols.
  local exported name
  exported="$(nm -gjU "$frameworks/libokp_ffi.dylib")"
  for name in okp_pairing_phone_start okp_pairing_phone_finish okp_pairing_phone_free; do
    if ! grep -qx "_$name" <<< "$exported"; then
      echo "build-macos-preview: libokp_ffi.dylib does not export $name of rust/crates/okp-pairing," \
        "which macos/Sources/OKPlayerShell/Verification/LoopbackPhone.swift needs" >&2
      return 1
    fi
  done
  cp "$OKP_MPV_PREFIX"/lib/*.dylib "$frameworks/"
  install_name_tool -id @rpath/libokp_ffi.dylib "$frameworks/libokp_ffi.dylib"
  local binary
  for binary in "$frameworks/"*.dylib; do relocate "$binary"; done
}

updater() {
  # The document types come from the same build of okp-core: a second one with other features
  # would compile it again.
  cargo_release -p okp-core --features signed-updates --bin okp-updater --bin okp-macos-document-types \
    2>&1 | tee "$output/updater-build.log"
  cp "$release/okp-updater" "$app/Contents/MacOS/"
  # CFBundleDocumentTypes and UTImportedTypeDeclarations, generated from okp-core's
  # media_formats; the Info.plist stamp below replaces both keys with them.
  "$release/okp-macos-document-types" "$work/document-types.plist"
}

link_shell() {
  finish shell "$output/swift-build.log"
  swift build -c release --product ok-player "${swiftpm[@]}" 2>&1 | tee -a "$output/swift-build.log"
}

case "$stage" in
  library | shell | updater) "$stage"; exit ;;
  package) link_shell ;;
  *)
    if $unit_tests; then
      bash "$root/scripts/macos-unit-tests.sh" ffi session core 2>&1 | tee "$output/tests.log"
    fi
    library
    shell
    updater
    link_shell
    if $unit_tests; then
      # The test bundle loads the same dylibs from the staging directory.
      bash "$root/scripts/macos-unit-tests.sh" swift 2>&1 | tee "$output/swift-test.log"
    fi ;;
esac

cp "$(swift build -c release --show-bin-path "${swiftpm[@]}")/ok-player" "$app/Contents/MacOS/ok-player"
relocate "$app/Contents/MacOS/ok-player"
cp "$frameworks/"*.dylib "$app/Contents/Frameworks/"

python3 "$root/scripts/generate-macos-info-plist.py" "$package/Info.plist" "$app/Contents/Info.plist" \
  --repo "$root" --build-number "${OKP_MACOS_BUILD_NUMBER:-0}" --main "$main_ref" \
  --document-types "$work/document-types.plist" | tee "$output/version.txt"
plutil -insert OKPPackageKind -string "ZIP preview" "$app/Contents/Info.plist"
plutil -insert OKPUpdateSigningMode -string "$signing_mode" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" | tee -a "$output/build.log"
icon_file="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIconFile' "$app/Contents/Info.plist")"
cp "$package/Resources/$icon_file" "$package/Resources/WelcomeIcon.png" "$app/Contents/Resources/"
cp "$root/LICENSE" "$root/LICENSE.LGPL-3.0" "$root/THIRD-PARTY-NOTICES.md" "$app/Contents/Resources/"
cp "$package/README.md" "$app/Contents/Resources/README.md"
cp "$OKP_MPV_PREFIX/provenance.json" "$app/Contents/Resources/runtime-provenance.json"

# Every nested binary first, then the bundle, with one identity.
signing="$root/scripts/macos-signing-identity.sh"
for binary in "$app/Contents/Frameworks/"*.dylib "$app/Contents/MacOS/"*; do
  bash "$signing" sign "$binary"
done
bash "$root/scripts/build-macos-jellyfin-keychain.sh" "$app"
bash "$signing" sign "$app"
{
  if test "$signing_mode" = ad-hoc; then
    echo "mode=ad-hoc"
  else
    echo "mode=self-signed identity=$OKP_CODESIGN_IDENTITY"
  fi
  codesign -d -r- "$app" 2>&1 | sed -n 's/^#* *designated => /designated_requirement=/p'
} | tee "$output/signing.txt"
{
  for binary in "$app/Contents/MacOS/ok-player" "$app/Contents/Frameworks/"*.dylib; do
    file "$binary"; lipo -archs "$binary"; otool -L "$binary"; otool -l "$binary"
  done
  codesign --verify --deep --strict --verbose=2 "$app"
  codesign -dv --verbose=2 "$app"
  codesign -d -r- "$app"
} > "$output/inspection.txt" 2>&1
# Archive exists before playback validation, so smoke failure never hides the app.
(cd "$output" && ditto -c -k --sequesterRsrc --keepParent 'OK Player.app' ok-player-macos-arm64.zip)
# Name the file relative to the checksum list, so `shasum -c` works wherever both land.
(cd "$output" && shasum -a 256 ok-player-macos-arm64.zip) | tee "$output/SHA256SUMS.txt"
# The archive itself must carry what the app reads to offer in-app updates.
python3 "$root/scripts/check-macos-update-bundle.py" "$output/ok-player-macos-arm64.zip" "$output/signing.txt" \
  | tee "$output/update-bundle.txt"
