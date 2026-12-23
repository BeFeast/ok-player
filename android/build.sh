#!/usr/bin/env bash
# Build OK Player for Android TV: build.sh [debug|release]
# debug: unit tests, and the app with its test app for the TV emulator.
# release: for TV boxes, signed when OKP_ANDROID_KEYSTORE and OKP_ANDROID_KEYSTORE_PASS
# (files) are set, otherwise unsigned.
set -euo pipefail
cd "$(dirname "$0")"
: "${ANDROID_HOME:?Set ANDROID_HOME to an Android SDK with platform 34 and build tools 34.0.0}"
gradle=(./gradlew --console=plain "--max-workers=${OKP_GRADLE_WORKERS:-2}")
# Only this kind's libraries go into the package.
[[ ! -d app/src/main/jniLibs ]] || find app/src/main/jniLibs -name '*.so' -delete
case "${1:-debug}" in
  debug)
    "${gradle[@]}" :app:testDebugUnitTest
    ./build-core.sh x86
    "${gradle[@]}" :app:assembleDebug :tvtest:assembleDebug
    echo "Built $PWD/app/build/outputs/apk/debug/app-debug.apk" ;;
  release)
    ./build-core.sh armeabi-v7a
    "${gradle[@]}" :app:assembleRelease
    apk="$PWD/app/build/outputs/apk/release/app-release-unsigned.apk"
    if [[ -n "${OKP_ANDROID_KEYSTORE:-}" ]]; then
      signer="$ANDROID_HOME/build-tools/34.0.0/apksigner"
      signed="${apk%-unsigned.apk}.apk"
      "$signer" sign --ks "$OKP_ANDROID_KEYSTORE" --ks-pass "file:${OKP_ANDROID_KEYSTORE_PASS:?}" \
        --out "$signed" "$apk"
      "$signer" verify --print-certs "$signed"
      apk="$signed"
    fi
    echo "Built $apk"
    sha256sum "$apk" ;;
  *) echo 'Usage: build.sh [debug|release]' >&2; exit 2 ;;
esac
