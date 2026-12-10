#!/usr/bin/env bash
# Exercise the GTK A–B shortcut with a real mpv session under a virtual display.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$(realpath "${1:-$ROOT/rust/target/debug/okp-linux-gtk}")"
WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT

mkdir -p "$WORK/config" "$WORK/state" "$WORK/cache"
ffmpeg -hide_banner -loglevel error -f lavfi -i 'testsrc2=s=320x180:r=24:d=20' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$WORK/loop.mkv"

if ! env LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$WORK" <<'SMOKE'
set -euo pipefail
BINARY="$1"
WORK="$2"
export GDK_BACKEND=x11 GDK_DEBUG=no-portals GSK_RENDERER=cairo GTK_A11Y=none
export OKP_DISABLE_MPRIS=1 OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_PLAYLIST_SMOKE=1 OKP_DEBUG_INTERACTIONS=1
export XDG_CONFIG_HOME="$WORK/config" XDG_STATE_HOME="$WORK/state" XDG_CACHE_HOME="$WORK/cache"

LOG="$WORK/app.log"
"$BINARY" "$WORK/loop.mkv" >"$LOG" 2>&1 &
app_pid=$!
cleanup() {
  kill -TERM "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
}
trap cleanup EXIT

wait_for() {
  local deadline=$((SECONDS + 10))
  while ((SECONDS < deadline)); do
    if grep -Eq -- "$1" "$LOG"; then return 0; fi
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  printf 'Missing player outcome: %s\n' "$1" >&2
  return 1
}

wait_for 'playlist-smoke: file-loaded loop\.mkv'
windows="$(xdotool search --onlyvisible --pid "$app_pid")"
window="${windows%%$'\n'*}"
xdotool windowfocus --sync "$window"
xdotool key --clearmodifiers l
wait_for 'ab-loop-smoke: A-B loop: start at [0-9:]+'
sleep 1.2
xdotool key --clearmodifiers l
wait_for 'ab-loop-smoke: A-B loop: [0-9:]+ - [0-9:]+'
xdotool key --clearmodifiers l
wait_for 'ab-loop-smoke: A-B loop cleared'
printf '%s\n' 'GTK A–B loop smoke passed'
SMOKE
then
  if [[ -f "$WORK/app.log" ]]; then tail -60 "$WORK/app.log" >&2; fi
  exit 1
fi
