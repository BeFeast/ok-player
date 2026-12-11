#!/usr/bin/env bash
# Exercise the cutroom-style URL form and live single-instance handoffs through GTK.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$(realpath "${1:-$ROOT/rust/target/debug/okp-linux-gtk}")"
WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT

mkdir -p "$WORK/http" "$WORK/config/ok-player" "$WORK/state" "$WORK/cache"
ffmpeg -hide_banner -loglevel error -f lavfi -i 'color=c=blue:s=320x180:r=24:d=30' \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -movflags +faststart "$WORK/http/clip.mp4"
cp "$WORK/http/clip.mp4" "$WORK/Next clip.mp4"

if ! env LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$WORK" <<'SMOKE'
set -euo pipefail
BINARY="$1"
WORK="$2"
export GDK_BACKEND=x11 GDK_DEBUG=no-portals GSK_RENDERER=cairo GTK_A11Y=none
export OKP_DISABLE_MPRIS=1 OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_PLAYLIST_SMOKE=1
export XDG_CONFIG_HOME="$WORK/config" XDG_STATE_HOME="$WORK/state" XDG_CACHE_HOME="$WORK/cache"
printf '%s\n' '{"version":2,"online_video":{"replay_cache_enabled":false}}' \
  > "$XDG_CONFIG_HOME/ok-player/settings.json"

python3 -u - "$WORK/http" >"$WORK/http.log" 2>&1 <<'PYTHON' &
import functools
import http.server
import sys

handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
    print(server.server_port)
    server.serve_forever()
PYTHON
server_pid=$!
app_pid=""
cleanup() {
  if [[ -n "$app_pid" ]]; then
    kill -TERM "$app_pid" 2>/dev/null || true
    wait "$app_pid" 2>/dev/null || true
  fi
  kill "$server_pid" 2>/dev/null || true
  wait "$server_pid" 2>/dev/null || true
}
trap cleanup EXIT

for _ in $(seq 1 50); do
  [[ -s "$WORK/http.log" ]] && break
  sleep 0.1
done
read -r port < "$WORK/http.log"
[[ "$port" =~ ^[0-9]+$ ]]
link() {
  python3 - "$1" "$2" "$3" <<'PYTHON'
import sys
from urllib.parse import quote
action, key, value = sys.argv[1:]
print(f"ok-player://{action}?{key}={quote(value, safe='')}")
PYTHON
}

APP_LOG="$WORK/app.log"
wait_for() {
  local deadline=$((SECONDS + 15))
  while ((SECONDS < deadline)); do
    if grep -Fq -- "$1" "$APP_LOG"; then
      return 0
    fi
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  printf 'Missing player outcome: %s\n' "$1" >&2
  return 1
}

"$BINARY" "$(link open url "http://127.0.0.1:$port/clip.mp4")" >"$APP_LOG" 2>&1 &
app_pid=$!
wait_for 'command line: open accepted: open'
wait_for 'playlist-smoke: file-loaded '
grep -E 'GET /clip\.mp4 HTTP/[0-9.]+" (200|206) ' "$WORK/http.log"

"$BINARY" "$(link next path "$WORK/Next clip.mp4")" >>"$WORK/forward.log" 2>&1
wait_for 'command line: next accepted: queue (next)'
"$BINARY" 'ok-player://open?url=edl%3A%2F%2Fignored.mp4' >>"$WORK/forward.log" 2>&1
wait_for 'command line: open rejected:'
# The invalid handoff must not produce another accepted open.
[[ "$(grep -Fc 'command line: open accepted: open' "$APP_LOG")" == 1 ]]
printf '%s\n' 'GTK integration links smoke passed'
SMOKE
then
  for log in "$WORK/app.log" "$WORK/forward.log" "$WORK/http.log"; do
    if [[ -f "$log" ]]; then tail -40 "$log" >&2; fi
  done
  exit 1
fi
