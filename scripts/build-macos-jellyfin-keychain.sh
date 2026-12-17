#!/usr/bin/env bash
set -euo pipefail
# Keep this small client's CDHash identical across changes to the parent.
# Never give an ad-hoc app access to the self-signed player's login.
app="${1:?expected app bundle path}"
identity="${OKP_CODESIGN_IDENTITY:--}"
[[ "$identity" != - ]] || exit 0
if [[ ! "$identity" =~ ^[0-9a-fA-F]{40}$ ]]; then
    echo 'Expected a signing certificate fingerprint.' >&2
    exit 1
fi
root="$(cd "$(dirname "$0")/.." && pwd)"
identity="$(printf '%s' "$identity" | tr '[:lower:]' '[:upper:]')"
helper="$app/Contents/Helpers/okp-jellyfin-keychain"
mkdir -p "$app/Contents/Helpers"
# The self-signed distribution key has no team partition. A toolchain
# upgrade must not silently lock existing users out of their saved login.
signer="$(printf '%s' "$identity" | shasum -a 256 | awk '{print $1}')"
expected=""
if [[ "$signer" == 37e0f2f8af07c6be4409b40ea57d17179f4b1fd049b3d22c6246cbc83d48d5e5 ]]; then
    expected=80aff669bff64444045f6bb0b7a82d029054a9be
fi
if [[ -n "${OKP_MACOS_JELLYFIN_HELPER:-}" && -n "$expected" ]]; then
    cp "$OKP_MACOS_JELLYFIN_HELPER" "$helper"
else
    xcrun clang -arch arm64 -mmacosx-version-min=14.0 -Os -fobjc-arc -Wno-deprecated-declarations \
        -DSIGNING_LEAF="\"$identity\"" -framework Security -framework Foundation \
        "$root/macos/Helpers/JellyfinKeychain.m" -o "$helper"
    options=(--force --sign "$identity" --identifier uk.oklabs.ok-player.jellyfin-keychain --options runtime --timestamp=none)
    if [[ -n "${OKP_CODESIGN_KEYCHAIN:-}" ]]; then options+=(--keychain "$OKP_CODESIGN_KEYCHAIN"); fi
    codesign "${options[@]}" "$helper"
fi
codesign --verify --strict -R="identifier \"uk.oklabs.ok-player.jellyfin-keychain\" and certificate leaf = H\"$identity\"" "$helper"
actual="$(codesign -dv --verbose=4 "$helper" 2>&1 | awk -F= '/^CDHash=/{print $2}')"
if [[ -n "$expected" && "$actual" != "$expected" ]]; then
    echo "Jellyfin Keychain identity changed. Supply the previous signed helper via OKP_MACOS_JELLYFIN_HELPER or migrate saved logins." >&2
    exit 1
fi
