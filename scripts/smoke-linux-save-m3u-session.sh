#!/usr/bin/env bash
# Exercise Save playlist from the GTK context menu and native save chooser.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$(realpath "${1:-$ROOT/rust/target/debug/okp-linux-gtk}")"
WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT

mkdir -p "$WORK/media" "$WORK/config" "$WORK/state" "$WORK/cache"
ffmpeg -hide_banner -loglevel error -f lavfi -i 'color=c=blue:s=320x180:r=24:d=25' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$WORK/media/Clip 1.mp4"
cp "$WORK/media/Clip 1.mp4" "$WORK/media/Clip 2.mp4"

if ! env LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$WORK" <<'SMOKE'
set -euo pipefail
BINARY="$1"
WORK="$2"
export GDK_BACKEND=x11 GDK_DEBUG=no-portals GSK_RENDERER=cairo GTK_A11Y=none
export OKP_DISABLE_MPRIS=1 OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_PLAYLIST_SMOKE=1 OKP_DEBUG_INTERACTIONS=1 OKP_FIXED_VIEWPORT_SMOKE=1
export XDG_CONFIG_HOME="$WORK/config" XDG_STATE_HOME="$WORK/state" XDG_CACHE_HOME="$WORK/cache"
export OKP_COMMAND_SEARCH_QUERY='Save playlist'
cd "$WORK"

LOG="$WORK/app.log"
"$BINARY" "$WORK/media/Clip 1.mp4" "$WORK/media/Clip 2.mp4" >"$LOG" 2>&1 &
app_pid=$!
cleanup() {
  kill -TERM "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
}
trap cleanup EXIT

wait_for() {
  local deadline=$((SECONDS + 10))
  while ((SECONDS < deadline)); do
    if grep -Fq -- "$1" "$LOG"; then return 0; fi
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  printf 'Missing player outcome: %s\n' "$1" >&2
  return 1
}

wait_for 'playlist-smoke: file-loaded Clip 1.mp4 index=0 count=2'
windows="$(xdotool search --onlyvisible --pid "$app_pid")"
window="${windows%%$'\n'*}"
xdotool windowfocus --sync "$window"
xdotool mousemove --window "$window" 200 200 click 3
wait_for 'interaction: player-context-menu-open'
xdotool key --delay 200 Return
chooser=""
for _ in $(seq 1 60); do
  chooser="$(xdotool search --onlyvisible --name '^Save playlist$' 2>/dev/null || true)"
  [[ -n "$chooser" ]] && break
  sleep 0.1
done
if [[ -z "$chooser" ]]; then
  echo 'Save playlist chooser did not open' >&2
  exit 1
fi
xdotool windowfocus --sync "${chooser%%$'\n'*}"
xdotool key --delay 100 ctrl+a
xdotool type --clearmodifiers --delay 12 "$WORK/Export"
xdotool key Return
for _ in $(seq 1 80); do
  [[ -f "$WORK/Export.m3u" ]] && break
  sleep 0.1
done

printf '%s\n' '#EXTM3U' "$WORK/media/Clip 1.mp4" "$WORK/media/Clip 2.mp4" >"$WORK/expected.m3u"
cmp "$WORK/expected.m3u" "$WORK/Export.m3u"
printf '%s\n' 'GTK Save playlist smoke passed'
SMOKE
then
  if [[ -f "$WORK/app.log" ]]; then tail -60 "$WORK/app.log" >&2; fi
  exit 1
fi
