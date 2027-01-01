#!/usr/bin/env bash
# Screenshots through the session's screenshot coordinator, end to end (#993).
#
# Plays a real video under a virtual display, pauses it, and presses the default keys:
#   C        saves a screenshot: the session encodes libmpv's raw frame and publishes it
#            into the Pictures folder without overwriting; the app logs the saved path;
#   Shift+C  copies the frame: the session stages a PNG, the shell puts it on the
#            clipboard, and the staged file is gone once consumed.
# A second save of the same paused frame must land next to the first, never over it, with
# the same pixels (the frame is paused). Each step must come from the session coordinator's
# events, which the app logs under `OKP_DEBUG_INTERACTIONS`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-screenshots-session-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg python3 realpath xdotool; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

# Only an empty directory or an earlier output of this smoke is ever cleared.
if [[ -n "$(ls -A "$OUT_DIR" 2>/dev/null)" && ! -f "$OUT_DIR/.okp-smoke-output" ]]; then
  echo "Refusing to clear $OUT_DIR: it is neither empty nor an earlier output of this smoke" >&2
  exit 2
fi
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"
touch "$OUT_DIR/.okp-smoke-output"
mkdir -p "$OUT_DIR/media"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=30' \
  -map 0:v:0 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 -an \
  "$OUT_DIR/media/Shot Source.mkv"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$ROOT/scripts/smoke-wait.sh" \
  "$ROOT/scripts/presentation-playback-probe.py" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
source "$3"
PROBE="$4"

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
export OKP_PICTURES_DIR="$OUT_DIR/pictures"
export OKP_DEBUG_INTERACTIONS=1
export OKP_DEBUG_PLAYLIST_SMOKE=1
export OKP_PRESENT_LOG="$OUT_DIR/presentation.jsonl"
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$OKP_PICTURES_DIR"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false }
}
JSON

LOG="$OUT_DIR/app.log"
"$BINARY" "$OUT_DIR/media/Shot Source.mkv" >"$LOG" 2>&1 &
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

log_has_times() {
  (( $(grep -cF -- "$1" "$LOG" 2>/dev/null || true) >= $2 ))
}
wait_for() { # needle count
  smoke_wait "$1($2)" "$app_pid" log_has_times "$1" "$2"
}

smoke_wait "the film is loaded" "$app_pid" smoke_file_has "$LOG" 'playlist-smoke: file-loaded'
# The file is open before its first frame is there, and a capture needs one.
smoke_wait "the film moves on the screen" "$app_pid" python3 -I "$PROBE" ready "$OKP_PRESENT_LOG" >/dev/null
window_id="$(xdotool search --name "OK Player" | head -n1)"
press() {
  xdotool windowfocus --sync "$window_id" 2>/dev/null || xdotool windowfocus "$window_id" || true
  xdotool key --clearmodifiers "$@"
}
shown_paused() {
  local last
  last="$(grep -F 'interaction: play-button paused=' "$LOG" | tail -n 1)"
  [[ "$last" == *"paused=$1 "* ]]
}
smoke_wait "the controls show playing" "$app_pid" shown_paused false
press space
within 20 smoke_wait "the controls show paused" "$app_pid" shown_paused true
press c
within 20 wait_for 'Screenshot saved to ' 1 || true
press c
within 20 wait_for 'Screenshot saved to ' 2 || true
press shift+c
within 20 wait_for 'Frame copied to clipboard from ' 1 || true
sleep 0.5
stop_app
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import struct
import sys
from pathlib import Path

out = Path(sys.argv[1])
log = (out / "app.log").read_text(encoding="utf-8", errors="replace").splitlines()
failures = []
saved = [line.split("Screenshot saved to ", 1)[1] for line in log if "Screenshot saved to " in line]
folder = out / "pictures" / "OK Player"
if len(saved) != 2:
    failures.append(f"expected two saved screenshots, the app logged {saved}")
else:
    paths = [Path(path) for path in saved]
    if paths[0] == paths[1]:
        failures.append("the second screenshot overwrote the first")
    for path in paths:
        if path.parent != folder:
            failures.append(f"saved outside the Pictures folder: {path}")
        elif not path.is_file():
            failures.append(f"the logged screenshot does not exist: {path}")
        else:
            data = path.read_bytes()
            if data[:8] != b"\x89PNG\r\n\x1a\n":
                failures.append(f"not a PNG: {path}")
            else:
                width, height = struct.unpack(">II", data[16:24])
                if (width, height) != (320, 180):
                    failures.append(f"{path.name} is {width}x{height}, expected the 320x180 frame")
    on_disk = sorted(p.name for p in folder.glob("*")) if folder.is_dir() else []
    if len(on_disk) != 2:
        failures.append(f"the Pictures folder holds {on_disk}")
    elif paths[0].is_file() and paths[1].is_file() and paths[0].read_bytes() != paths[1].read_bytes():
        failures.append("the two saves of the paused frame differ: playback was not paused")
events = [line.split("=", 1)[1] for line in log if line.startswith("interaction: screenshot-event=")]
if events.count("capture-dispatched") != 3 or events.count("saved") != 2 or events.count("clipboard-ready") != 1:
    failures.append(f"the session coordinator did not carry the captures: {events}")
copied = [line.split("Frame copied to clipboard from ", 1)[1] for line in log if "Frame copied to clipboard from " in line]
if len(copied) != 1:
    failures.append(f"expected one copied frame, the app logged {copied}")
elif Path(copied[0]).exists():
    failures.append(f"the clipboard staging file was left behind: {copied[0]}")
if any("Screenshot failed" in line or "Canceled stale screenshot" in line for line in log):
    failures.append("a capture failed or was canceled: " + "; ".join(
        line for line in log if "Screenshot failed" in line or "Canceled stale" in line))

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("screenshots session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  [[ -f "$OUT_DIR/app.log" ]] && { echo "--- app log ---" >&2; grep -E 'creenshot|Frame|clipboard|panic|rror' "$OUT_DIR/app.log" | tail -30 >&2; }
  exit 1
fi

tail -5 "$OUT_DIR/session.log"
