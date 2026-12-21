#!/usr/bin/env bash
# Repeated cold-launch check for #771: on the native Wayland DMA-BUF path a
# cold launch could keep a normal window with no video at all.
#
# mpv's DMA-BUF output adds its subsurface under the player's embed parent.
# Adding a subsurface is double-buffered on the parent, so the video is not
# shown until that parent commits again. Each run starts a fresh headless
# KWin (`kwin_wayland --virtual`), launches the player on a clip with the
# client protocol trace on (WAYLAND_DEBUG=client), and asserts from the trace
# that every nested subsurface (the embed parent and mpv's video tree under it)
# was followed by a
# commit of its parent. A run whose engine did not pick the DMA-BUF output is
# a harness fault, not a pass.
#
# A single run cannot see a 10% failure; the default is 30 runs.
#
# usage: smoke-linux-cold-launch-video.sh --binary PATH --clip PATH
#            [--libdir DIR] [--runs N] [--root DIR] [--settle SECONDS]
#   --libdir  directory with the patched libmpv (prepended to LD_LIBRARY_PATH)
# Exit 0 = every run mapped its video; 1 = at least one run lost it;
# 2 = harness fault.
set -uo pipefail

HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
BINARY=""
CLIP=""
LIBDIR=""
RUNS=30
SETTLE=10
ROOT="${OKP_COLD_LAUNCH_ROOT:-/var/tmp/okp-cold-launch}"

while [ $# -gt 0 ]; do
  case "$1" in
    --binary) BINARY="$2"; shift 2 ;;
    --clip) CLIP="$2"; shift 2 ;;
    --libdir) LIBDIR="$2"; shift 2 ;;
    --runs) RUNS="$2"; shift 2 ;;
    --root) ROOT="$2"; shift 2 ;;
    --settle) SETTLE="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -x "$BINARY" ] || { echo "harness: --binary is not executable" >&2; exit 2; }
[ -f "$CLIP" ] || { echo "harness: --clip is missing" >&2; exit 2; }
command -v kwin_wayland >/dev/null || { echo "harness: kwin_wayland missing" >&2; exit 2; }
command -v dbus-run-session >/dev/null || { echo "harness: dbus-run-session missing" >&2; exit 2; }

rm -rf "$ROOT"; mkdir -p "$ROOT"
lost=0
faults=0
for run in $(seq 1 "$RUNS"); do
  dir="$ROOT/$(printf %03d "$run")"
  mkdir -p "$dir/xdg" "$dir/home"
  chmod 700 "$dir/xdg"
  socket="okp-cold-$run"
  env -i PATH="$PATH" HOME="$dir/home" XDG_RUNTIME_DIR="$dir/xdg" \
    LD_LIBRARY_PATH="${LIBDIR:+$LIBDIR:}${LD_LIBRARY_PATH:-}" \
    BINARY="$BINARY" CLIP="$CLIP" SOCKET="$socket" SETTLE="$SETTLE" DIR="$dir" \
    dbus-run-session -- bash -c '
      kwin_wayland --virtual --width 1280 --height 720 --socket "$SOCKET" \
        --no-global-shortcuts --no-lockscreen >"$DIR/kwin.log" 2>&1 &
      kwin=$!
      for _ in $(seq 1 50); do [ -S "$XDG_RUNTIME_DIR/$SOCKET" ] && break; sleep 0.2; done
      WAYLAND_DISPLAY="$SOCKET" GDK_BACKEND=wayland OKP_WAYLAND_DMABUF=1 \
        OKP_DISABLE_AUDIO_DEVICES=1 WAYLAND_DEBUG=client \
        "$BINARY" "$CLIP" >"$DIR/app.log" 2>"$DIR/trace.log" &
      app=$!
      sleep "$SETTLE"
      kill "$app" 2>/dev/null; sleep 1; kill -9 "$app" 2>/dev/null
      kill "$kwin" 2>/dev/null; wait 2>/dev/null
    '
  verdict="$(python3 -I "$HERE/cold_launch_video_verdict.py" "$dir/trace.log" "$dir/app.log")"
  echo "run $run: $verdict"
  case "$verdict" in
    video*) rm -f "$dir/trace.log" ;;
    no-video*) lost=$((lost + 1)) ;;
    *) faults=$((faults + 1)) ;;
  esac
done
echo "cold launches: $RUNS, without video: $lost, harness faults: $faults"
[ "$faults" -eq 0 ] || exit 2
[ "$lost" -eq 0 ] || exit 1
exit 0
