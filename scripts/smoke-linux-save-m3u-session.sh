#!/usr/bin/env bash
# Exercise Save playlist from the GTK context menu and native save chooser.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_SMOKE_WAIT="$ROOT/scripts/smoke-wait.sh" # for the session below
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
source "$OKP_SMOKE_WAIT"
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

log_has() { grep -Fq -- "$1" "$LOG"; }
wait_for() { smoke_wait "$1" "$app_pid" log_has "$1"; }

wait_for 'playlist-smoke: file-loaded Clip 1.mp4 index=0 count=2'
windows="$(xdotool search --onlyvisible --pid "$app_pid")"
window="${windows%%$'\n'*}"
xdotool windowfocus --sync "$window"
xdotool mousemove --window "$window" 200 200 click 3
within 10 wait_for 'interaction: player-context-menu-open'
xdotool key --delay 200 Return
within 10 smoke_wait 'the Save playlist chooser' "$app_pid" \
  xdotool search --onlyvisible --name '^Save playlist$' >/dev/null
chooser="$(xdotool search --onlyvisible --name '^Save playlist$')"
printf '%s\n' '#EXTM3U' "$WORK/media/Clip 1.mp4" "$WORK/media/Clip 2.mp4" >"$WORK/expected.m3u"
xdotool windowfocus --sync "${chooser%%$'\n'*}"
xdotool key --delay 100 ctrl+a
xdotool type --clearmodifiers --delay 12 "$WORK/Export"
xdotool key Return
within 10 smoke_wait 'the saved playlist, as it should be' "$app_pid" cmp -s "$WORK/expected.m3u" "$WORK/Export.m3u" ||
  { cmp "$WORK/expected.m3u" "$WORK/Export.m3u"; exit 1; }
printf '%s\n' 'GTK Save playlist smoke passed'
SMOKE
then
  if [[ -f "$WORK/app.log" ]]; then tail -60 "$WORK/app.log" >&2; fi
  exit 1
fi
