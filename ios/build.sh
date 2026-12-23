#!/usr/bin/env bash
# Generate the project, run the tests and build OK Player Remote.
#
#   ./build.sh simulator   Debug build for the simulator
#   ./build.sh device      Release build with automatic development signing;
#                          needs OKP_IOS_TEAM_ID in the environment
#
# OKP_IOS_BUILD sets the build number.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p Generated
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
  *) echo 'Usage: build.sh [simulator|device]' >&2; exit 2 ;;
esac
if [[ -n "${OKP_IOS_BUILD:-}" ]]; then options+=("CURRENT_PROJECT_VERSION=$OKP_IOS_BUILD"); fi
xcodebuild -quiet -project OKPlayerRemote.xcodeproj -scheme OKPlayerRemote -derivedDataPath .build-xcode "${options[@]}" build
app="$PWD/.build-xcode/Build/Products/$products/OKPlayerRemote.app"
if [[ "${1:-simulator}" = device ]]; then codesign --verify --deep --strict "$app"; fi
printf 'Built %s\n' "$app"
