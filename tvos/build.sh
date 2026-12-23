#!/usr/bin/env bash
# Build a development-signed tvOS app. Provision user access separately after installation.
set -euo pipefail
cd "$(dirname "$0")"
rust_target=aarch64-apple-tvos
sdk=appletvos
case "${1:-device}" in
  device) : "${OKP_TV_TEAM_ID:?Set OKP_TV_TEAM_ID for automatic development signing}"
          destination="generic/platform=tvOS"
          signing=(-allowProvisioningUpdates "DEVELOPMENT_TEAM=$OKP_TV_TEAM_ID")
          if [[ -n "${OKP_TV_UDID:-}" ]]; then
            destination="platform=tvOS,id=$OKP_TV_UDID"
            signing+=(-allowProvisioningDeviceRegistration)
          fi ;;
  unsigned) destination="generic/platform=tvOS"; signing=(CODE_SIGNING_ALLOWED=NO) ;;
  simulator) destination="generic/platform=tvOS Simulator"; signing=(CODE_SIGN_IDENTITY=- ARCHS=arm64)
             rust_target=aarch64-apple-tvos-sim; sdk=appletvsimulator ;;
  *) echo 'Usage: build.sh [device|unsigned|simulator]' >&2; exit 2 ;;
esac
# Keep runtime enrollment entirely outside build subprocesses and the app.
unset OKP_TV_ACCESS_TOKEN OKP_TV_SERVER_ID OKP_TV_USER_ID OKP_TV_DEVICE_ID OKP_TV_ROUTE_IP OKP_TV_PRIVATE_LIBRARIES
mkdir -p Generated
python3 - <<'PY'
import os, pathlib, plistlib, urllib.parse
server = os.getenv('OKP_TV_SERVER_URL', '')
if server:
    url = urllib.parse.urlsplit(server)
    if (url.scheme != 'https' or not url.hostname or url.username is not None
            or url.password is not None or '?' in server or '#' in server or '\\' in server):
        raise SystemExit('Only a bare HTTPS server URL with optional base path is allowed')
pathlib.Path('Generated/Server.plist').write_bytes(plistlib.dumps({'Server': server}))
PY
unset OKP_TV_SERVER_URL
python3 ../scripts/generate-macos-palette.py ../brand/palette.json Generated/Palette.swift
swift test
export TVOS_DEPLOYMENT_TARGET=17.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build-rust}"
cargo rustc --locked --manifest-path ../rust/Cargo.toml --target "$rust_target" \
  --release -p okp-ffi --lib --crate-type staticlib
products="$CARGO_TARGET_DIR/$rust_target/release"
cp "$products/libokp_ffi.a" Generated/
python3 - "$products" <<'PY'
import pathlib, shutil, sys
headers = pathlib.Path(sys.argv[1]).glob('build/okp-ffi-*/out/okp_core.h')
shutil.copyfile(max(headers, key=lambda file: file.stat().st_mtime), 'Generated/okp_core.h')
PY
"${XCODEGEN:-xcodegen}" generate
xcodebuild -project OKPlayerTV.xcodeproj -scheme OKPlayerTV -configuration Release \
  -destination "$destination" -derivedDataPath .build-xcode "${signing[@]}" build
app="$PWD/.build-xcode/Build/Products/Release-$sdk/OKPlayerTV.app"
test -s "$app/Assets.car"
# Fail closed if actool never associated the layered icon with the app.
python3 - "$app" <<'PY'
import pathlib, plistlib, sys
app = pathlib.Path(sys.argv[1])
info = plistlib.loads((app / 'Info.plist').read_bytes())
icons = info.get('CFBundleIcons', {})
if not icons.get('CFBundlePrimaryIcon') and not info.get('CFBundleIconName'):
    raise SystemExit('Missing primary icon in compiled app')
print('Compiled app icon:', icons.get('CFBundlePrimaryIcon') or info.get('CFBundleIconName'))
PY
if [[ "${1:-device}" = device ]]; then
  codesign --verify --deep --strict "$app"
fi
printf 'Built %s\n' "$app"
