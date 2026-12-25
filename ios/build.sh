#!/usr/bin/env bash
# Generate the project, run the tests and build OK Player Remote.
#
#   ./build.sh library     Only the pairing library, which `swift test` needs too
#   ./build.sh simulator   Debug build for the simulator
#   ./build.sh device      Release build with automatic development signing;
#                          needs OKP_IOS_TEAM_ID in the environment
#
# OKP_IOS_BUILD sets the build number.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p Generated

# rust/crates/okp-pairing for the Mac (tests), the phone and its simulator, in one framework.
library() {
  local target out=Generated/OkpPairing.xcframework headers=Generated/okp-pairing parts=()
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build-rust}" IPHONEOS_DEPLOYMENT_TARGET=17.0
  # With a macOS target set, rustc cannot load the crate's own macros.
  unset SDKROOT MACOSX_DEPLOYMENT_TARGET
  mkdir -p "$headers"
  cp ../rust/crates/okp-pairing/include/okp_pairing.h "$headers/"
  printf 'module OkpPairing {\n  header "okp_pairing.h"\n  export *\n}\n' > "$headers/module.modulemap"
  for target in aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim; do
    cargo rustc --quiet --locked --manifest-path ../rust/Cargo.toml -p okp-pairing --release --lib \
      --crate-type staticlib --target "$target"
    parts+=(-library "$CARGO_TARGET_DIR/$target/release/libokp_pairing.a" -headers "$headers")
  done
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
if [[ -n "${OKP_IOS_BUILD:-}" ]]; then options+=("CURRENT_PROJECT_VERSION=$OKP_IOS_BUILD"); fi
xcodebuild -quiet -project OKPlayerRemote.xcodeproj -scheme OKPlayerRemote -derivedDataPath .build-xcode "${options[@]}" build
app="$PWD/.build-xcode/Build/Products/$products/OKPlayerRemote.app"
if [[ "${1:-simulator}" = device ]]; then codesign --verify --deep --strict "$app"; fi
printf 'Built %s\n' "$app"
