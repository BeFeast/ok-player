#!/usr/bin/env bash
# Generate the project, run the tests and build OK Player Remote.
#
#   ./build.sh library     Only the Rust library, which `swift test` needs too
#   ./build.sh simulator   Debug build for the simulator
#   ./build.sh device      Release build with automatic development signing;
#                          needs OKP_IOS_TEAM_ID in the environment
#
# OKP_IOS_BUILD sets the build number.
# OKP_IOS_SETUP=1 makes a build that can be paired from its launch environment, see RemoteKit/Setup.swift.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p Generated
# Cheap, and neither `swift test` nor the long build says it so plainly.
python3 ../scripts/check-iphone-type-names.py

# One framework for the Mac (tests), the phone and its simulator. The app also plays its own library
# with rust/crates/okp-ffi, which has all of okp-pairing inside. A second copy beside it would define
# hundreds of symbols twice, so the phone gets okp-ffi alone. The tests need only the pairing.
library() {
  local target crate out=Generated/OkpPairing.xcframework headers=Generated/okp-pairing parts=()
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build-rust}" IPHONEOS_DEPLOYMENT_TARGET=17.0
  # With a macOS target set, rustc cannot load the crate's own macros.
  unset SDKROOT MACOSX_DEPLOYMENT_TARGET
  mkdir -p "$headers"
  cp ../rust/crates/okp-pairing/include/okp_pairing.h "$headers/"
  printf 'module OkpPairing {\n  header "okp_pairing.h"\n  export *\n}\n' > "$headers/module.modulemap"
  for target in aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim; do
    crate=okp-ffi
    if [[ $target = *-darwin ]]; then crate=okp-pairing; fi
    cargo rustc --quiet --locked --manifest-path ../rust/Cargo.toml -p "$crate" --release --lib \
      --crate-type staticlib --target "$target"
    parts+=(-library "$CARGO_TARGET_DIR/$target/release/lib${crate/-/_}.a" -headers "$headers")
  done
  python3 - "$CARGO_TARGET_DIR/aarch64-apple-ios/release" <<'PY'
import pathlib, shutil, sys
headers = pathlib.Path(sys.argv[1]).glob('build/okp-ffi-*/out/okp_core.h')
shutil.copyfile(max(headers, key=lambda file: file.stat().st_mtime), 'Generated/okp_core.h')
PY
  rm -rf "$out"
  xcodebuild -quiet -create-xcframework "${parts[@]}" -output "$out"
}
library
if [[ "${1:-}" = library ]]; then exit; fi
python3 ../scripts/generate-macos-palette.py ../brand/palette.json Generated/Palette.swift
"${XCODEGEN:-xcodegen}" generate --quiet
case "${1:-simulator}" in
  simulator) products=Debug-iphonesimulator
             options=(-configuration Debug -destination 'generic/platform=iOS Simulator' ARCHS=arm64 CODE_SIGN_IDENTITY=-) ;;
  device) : "${OKP_IOS_TEAM_ID:?Set OKP_IOS_TEAM_ID for automatic development signing}"
          swift test
          products=Release-iphoneos
          options=(-configuration Release -destination 'generic/platform=iOS' -allowProvisioningUpdates
                   "DEVELOPMENT_TEAM=$OKP_IOS_TEAM_ID") ;;
  *) echo 'Usage: build.sh [library|simulator|device]' >&2; exit 2 ;;
esac
options+=("OKP_SOURCE_SHA=$(git describe --always --abbrev=40 --dirty --exclude '*')")
if [[ -n "${OKP_IOS_BUILD:-}" ]]; then options+=("CURRENT_PROJECT_VERSION=$OKP_IOS_BUILD"); fi
if [[ "${OKP_IOS_SETUP:-}" = 1 ]]; then options+=('SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_REMOTE_SETUP'); fi
xcodebuild -quiet -project OKPlayerRemote.xcodeproj -scheme OKPlayerRemote -derivedDataPath .build-xcode "${options[@]}" build
app="$PWD/.build-xcode/Build/Products/$products/OKPlayerRemote.app"
if [[ "${1:-simulator}" = device ]]; then codesign --verify --deep --strict "$app"; fi
printf 'Built %s\n' "$app"
