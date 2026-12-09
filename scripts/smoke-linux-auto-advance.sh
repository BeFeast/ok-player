#!/usr/bin/env bash
# Auto-advance across a folder, end to end (#895).
#
# Opens the first of three short fixtures from the command line, the way a file manager
# does, and lets the real engine play to the end of each. The session playlist lists the
# folder off the UI thread, and each end of file must open the next sibling in natural
# order ("Part 2" before "Part 10"), then return to idle after the last. The app reports
# every loaded file and the return to idle on stderr (`OKP_DEBUG_PLAYLIST_SMOKE`), so the
# check reads what played, in which order, and where Up Next stood each time.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-auto-advance-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg python3 realpath; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/media"

# Named so that a plain byte sort would play them in the wrong order.
for name in "Part 10" "Part 2" "Part 1"; do
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i 'color=c=0x2277cc:s=320x180:r=24:d=2' \
    -map 0:v:0 -c:v libx264 -preset ultrafast -tune stillimage \
    -pix_fmt yuv420p -g 24 -an "$OUT_DIR/media/$name.mkv"
done
# Not media: the folder listing must leave it out.
printf 'notes\n' >"$OUT_DIR/media/notes.txt"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"

export GDK_BACKEND=x11
export GDK_DEBUG=no-portals
export GSK_RENDERER=cairo
export GIO_USE_PORTALS=0
export GTK_USE_PORTAL=0
export GTK_A11Y=none
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export LIBGL_ALWAYS_SOFTWARE=1
export OKP_DISABLE_MPRIS=1
export OKP_SKIP_UPDATE_CHECK=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_PLAYLIST_SMOKE=1
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": true, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false }
}
JSON

LOG="$OUT_DIR/app.log"
"$BINARY" "$OUT_DIR/media/Part 1.mkv" >"$LOG" 2>&1 &
app_pid=$!
stop_app() {
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
}
trap stop_app EXIT

deadline=$((SECONDS + 120))
while ((SECONDS < deadline)); do
  grep -qF 'playlist-smoke: eof-idle' "$LOG" 2>/dev/null && break
  kill -0 "$app_pid" 2>/dev/null || break
  sleep 0.2
done
sleep 0.5
stop_app
trap - EXIT

python3 - "$LOG" "$OUT_DIR/results.txt" <<'PY'
import sys

log, results = sys.argv[1:3]
lines = [line.strip() for line in open(log, encoding="utf-8", errors="replace")]
events = [line.split("playlist-smoke: ", 1)[1] for line in lines if "playlist-smoke: " in line]
with open(results, "w", encoding="utf-8") as stream:
    stream.write("\n".join(events) + "\n")
loaded = [event for event in events if event.startswith("file-loaded ")]
expected = [
    "file-loaded Part 1.mkv index=0 count=3",
    "file-loaded Part 2.mkv index=1 count=3",
    "file-loaded Part 10.mkv index=2 count=3",
]
failures = []
# The first load can land before the folder listing: Up Next then still holds only the
# opened file. What matters is that it is Part 1, and that every later load sees the folder.
if not loaded or not loaded[0].startswith("file-loaded Part 1.mkv index=0 count="):
    failures.append(f"the opened file did not play first: {loaded[:1]}")
if loaded[1:] != expected[1:]:
    failures.append(f"auto-advance played {loaded[1:]}, expected {expected[1:]}")
if not events or events[-1] != "eof-idle":
    failures.append(f"the last file did not return to idle: {events[-3:]}")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("auto-advance smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  [[ -f "$OUT_DIR/app.log" ]] && { echo "--- app log ---" >&2; tail -40 "$OUT_DIR/app.log" >&2; }
  exit 1
fi

tail -20 "$OUT_DIR/session.log"
cat "$OUT_DIR/results.txt"
