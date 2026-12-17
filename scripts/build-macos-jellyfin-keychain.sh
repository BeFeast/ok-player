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
leaf="$(printf '%s' "$identity" | tr '[:upper:]' '[:lower:]')"
requirement="identifier \"uk.oklabs.ok-player.jellyfin-keychain\" and certificate leaf = H\"$leaf\""
if [[ "$leaf" == c559d043379c4cb20ab2a1432b593e89aa7706a6 ]]; then
    # Only an unset override selects the in-tree client. An explicit
    # empty, absent or modified input must fail closed.
    input="${OKP_MACOS_JELLYFIN_HELPER-$root/macos/Helpers/okp-jellyfin-keychain.signed}"
    if [[ ! -f "$input" || -L "$input" || -d "$helper" || -L "$helper" ]]; then
        echo 'Supply the original signed Keychain helper via OKP_MACOS_JELLYFIN_HELPER.' >&2
        exit 1
    fi
    # Validate the exact bytes we will install. Never re-sign this client.
    staged="$(mktemp "$app/Contents/Helpers/.jellyfin.XXXXXX")"
    trap 'rm -f -- "$staged"' EXIT
    cat < "$input" > "$staged"
    digest="$(shasum -a 256 < "$staged" | awk '{print $1}')"
    if [[ "$digest" != 05898083c2426cf969b90c9d0aee2d165fb9bd733802d284fb29b531f7c21455 ]]; then
        echo 'The signed Keychain helper has changed.' >&2
        exit 1
    fi
    chmod 755 "$staged"
    codesign --verify --deep --strict -R="$requirement" "$staged"
    cdhash="$(codesign -dv --verbose=4 "$staged" 2>&1 | awk -F= '/^CDHash=/{print $2}')"
    designated="$(codesign -d -r- "$staged" 2>&1 | sed -n 's/^designated => //p')"
    if [[ "$cdhash" != 80aff669bff64444045f6bb0b7a82d029054a9be || "$designated" != "$requirement" ]]; then
        echo 'The Keychain helper signing identity has changed.' >&2
        exit 1
    fi
    mv -f "$staged" "$helper"
    trap - EXIT
else
    xcrun clang -arch arm64 -mmacosx-version-min=14.0 -Os -fobjc-arc -Wno-deprecated-declarations \
        -DSIGNING_LEAF="\"$identity\"" -framework Security -framework Foundation \
        "$root/macos/Helpers/JellyfinKeychain.m" -o "$helper"
    options=(--force --sign "$identity" --identifier uk.oklabs.ok-player.jellyfin-keychain --options runtime --timestamp=none)
    if [[ -n "${OKP_CODESIGN_KEYCHAIN:-}" ]]; then options+=(--keychain "$OKP_CODESIGN_KEYCHAIN"); fi
    codesign "${options[@]}" "$helper"
    codesign --verify --strict -R="$requirement" "$helper"
fi
