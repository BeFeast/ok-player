#!/usr/bin/env bash
# Close the player and start it again without a file: Up Next comes back paused at its place
# (#993). A start with a file, and a start after Close Media, bring nothing back.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$(realpath "${1:-$ROOT/rust/target/debug/okp-linux-gtk}")"
WORK="$(mktemp -d)"
# The player gives the write of the queue a second and a half. A busy disk of a build machine
# can need longer for one flush, so the profile is in memory where that is possible.
CONFIG="$(mktemp -d -p /dev/shm 2>/dev/null || mktemp -d)"
trap 'rm -rf -- "$WORK" "$CONFIG"' EXIT

mkdir -p "$WORK/media" "$CONFIG/ok-player" "$WORK/state" "$WORK/cache"
for name in a b c; do
  ffmpeg -hide_banner -loglevel error -f lavfi -i 'color=c=blue:s=320x180:r=24:d=120' \
    -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$WORK/media/$name.mkv"
done

if ! env LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$WORK" "$CONFIG" <<'SMOKE'
set -euo pipefail
BINARY="$1"
WORK="$2"
CONFIG="$3"
export GDK_BACKEND=x11 GDK_DEBUG=no-portals GSK_RENDERER=cairo GTK_A11Y=none
export OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_PLAYLIST_SMOKE=1
export XDG_CONFIG_HOME="$CONFIG" XDG_STATE_HOME="$WORK/state" XDG_CACHE_HOME="$WORK/cache"
SAVED="$CONFIG/ok-player/queue-resume.json"
app_pid=""
APP_LOG=""
stop() {
  [[ -n "$app_pid" ]] || return 0
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 200); do
    kill -0 "$app_pid" 2>/dev/null || { app_pid=""; return 0; }
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  app_pid=""
  echo "The player did not close" >&2
  return 1
}
trap stop EXIT

start() {
  APP_LOG="$WORK/$1.log"
  shift
  "$BINARY" "$@" >"$APP_LOG" 2>&1 &
  app_pid=$!
}
wait_for() {
  local what="$1"
  shift
  for _ in $(seq 1 300); do
    if "$@"; then return 0; fi
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  echo "Never happened: $what" >&2
  return 1
}
logged() { grep -Fq -- "$1" "$APP_LOG"; }
player() {
  gdbus call --session --timeout 5 --dest org.mpris.MediaPlayer2.okplayer \
    --object-path /org/mpris/MediaPlayer2 --method "$@"
}
property() {
  player org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player "$1" 2>/dev/null || true
}
status() { [[ "$(property PlaybackStatus)" == *"'$1'"* ]]; }
seconds() {
  local value
  value="$(property Position | grep -oE '[0-9]{4,}' | tail -1 || true)"
  echo $((${value:-0} / 1000000))
}
past() { (($(seconds) >= $1)); }

start first "$WORK/media/a.mkv" "$WORK/media/b.mkv" "$WORK/media/c.mkv"
wait_for 'the first film loads' logged 'file-loaded a.mkv index=0 count=3'
wait_for 'the first film plays' status Playing
player org.mpris.MediaPlayer2.Player.Next >/dev/null
wait_for 'the second film loads' logged 'file-loaded b.mkv index=1 count=3'
wait_for 'the second film plays' past 1
player org.mpris.MediaPlayer2.Player.Seek 60000000 >/dev/null
wait_for 'the second film is past a minute' past 60
stop
[[ -s "$SAVED" ]] || { echo 'The queue was not kept' >&2; exit 1; }

start second
wait_for 'the queue comes back' logged 'file-loaded b.mkv index=1 count=3'
wait_for 'the queue is paused' status Paused
wait_for 'the place comes back' past 60
place="$(seconds)"
sleep 2
status Paused && [[ "$(seconds)" == "$place" ]] || { echo 'It played on its own' >&2; exit 1; }
((place < 80)) || { echo "The place moved to $place s" >&2; exit 1; }
[[ ! -e "$SAVED" ]] || { echo 'The saved queue was not used up' >&2; exit 1; }
player org.mpris.MediaPlayer2.Player.Play >/dev/null
wait_for 'Play goes on from there' past "$((place + 1))"
stop

start third "$WORK/media/c.mkv"
wait_for 'the named film loads' logged 'file-loaded c.mkv'
wait_for 'the named film plays' status Playing
sleep 1
if logged 'file-loaded b.mkv'; then echo 'The old queue came over a named film' >&2; exit 1; fi
player org.mpris.MediaPlayer2.Player.Stop >/dev/null
wait_for 'the film is closed' status Stopped
stop

start fourth
wait_for 'the player is up' status Stopped
sleep 2
if logged 'file-loaded'; then echo 'Closed media came back' >&2; exit 1; fi
status Stopped
stop
echo 'Queue resume smoke passed.'
SMOKE
then
  for log in "$WORK"/*.log; do
    if [[ -f "$log" ]]; then echo "--- ${log##*/}" >&2; tail -40 "$log" >&2; fi
  done
  exit 1
fi
