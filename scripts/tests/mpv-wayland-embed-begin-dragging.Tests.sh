#!/usr/bin/env bash
# Behavioural regression for embedded Wayland begin_dragging NULL-toplevel guard (#677).
# Compiles the actual patched video/out/wayland_common.c from the candidate mpv
# source tree and invokes begin_dragging directly.
set -euo pipefail

SOURCE="${1:?usage: mpv-wayland-embed-begin-dragging.Tests.sh <mpv-source> <meson-build>}"
BUILD="${2:?usage: mpv-wayland-embed-begin-dragging.Tests.sh <mpv-source> <meson-build>}"
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
HARNESS="$ROOT/scripts/tests/mpv-wayland-embed-begin-dragging.c"

source "$ROOT/scripts/linux-candidate-toolchain.sh"

[[ -f "$SOURCE/video/out/wayland_common.c" ]] || {
  echo "Missing mpv Wayland common source: $SOURCE" >&2
  exit 2
}
[[ -f "$BUILD/config.h" ]] || {
  echo "Missing configured mpv build tree: $BUILD" >&2
  exit 2
}

WORK="$(okp_candidate_tool mktemp -d -t okp-mpv-wayland-drag-test.XXXXXX)"
trap 'okp_candidate_tool rm -rf -- "$WORK"' EXIT

headers=(
  video/out/idle-inhibit-unstable-v1.h
  video/out/text-input-unstable-v3.h
  video/out/linux-dmabuf-unstable-v1.h
  video/out/presentation-time.h
  video/out/xdg-activation-v1.h
  video/out/xdg-decoration-unstable-v1.h
  video/out/xdg-shell.h
  video/out/viewporter.h
  video/out/content-type-v1.h
  video/out/single-pixel-buffer-v1.h
  video/out/fractional-scale-v1.h
)

if grep -q '#define HAVE_WAYLAND_PROTOCOLS_1_32 1' "$BUILD/config.h"; then
  headers+=(video/out/cursor-shape-v1.h)
fi
if grep -q '#define HAVE_WAYLAND_PROTOCOLS_1_38 1' "$BUILD/config.h"; then
  headers+=(video/out/fifo-v1.h)
fi
if grep -q '#define HAVE_WAYLAND_PROTOCOLS_1_41 1' "$BUILD/config.h"; then
  headers+=(video/out/color-management-v1.h)
fi

okp_candidate_tool ninja -C "$BUILD" "${headers[@]}" >/dev/null
okp_candidate_tool cc \
  -std=c11 -D_GNU_SOURCE -DNDEBUG \
  -ffunction-sections -fdata-sections -Wl,--gc-sections \
  -I"$BUILD" -I"$BUILD/video/out" -I"$SOURCE" \
  "$HARNESS" \
  -o "$WORK/mpv-wayland-embed-begin-dragging"

"$WORK/mpv-wayland-embed-begin-dragging"
