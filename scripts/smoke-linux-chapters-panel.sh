#!/usr/bin/env bash
# The Chapters panel through the session's chapters view, end to end (#993).
#
# Plays two real files under a virtual display with the panel open on the Chapters tab:
#   1. a file with three embedded chapters: the panel lists them with the session's
#      heading, titles and time labels, and the shell's cached frames attach as
#      thumbnails once its warm-up has written them;
#   2. a short file without chapters: the panel shows the Linux empty state and the
#      Detect chapters row; activating that row resolves to the honest no-engine status.
# The app prints every rendered panel as the session view's JSON on stderr
# (`OKP_DEBUG_INTERACTIONS`), so the check reads what the panel rendered, not pixels.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-chapters-panel-smoke}"
if [[ "$BINARY" == */* ]]; then
  BINARY="$(realpath -m "$BINARY")"
fi
OUT_DIR="$(realpath -m "$OUT_DIR")"

for tool in xvfb-run dbus-run-session ffmpeg python3 realpath xdotool xwininfo; do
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
mkdir -p "$OUT_DIR/chaptered" "$OUT_DIR/plain"

cat >"$OUT_DIR/chapters.txt" <<'META'
;FFMETADATA1
[CHAPTER]
TIMEBASE=1/1000
START=0
END=8000
title=Alpha Scene
[CHAPTER]
TIMEBASE=1/1000
START=8000
END=16000
title=Beta Scene
[CHAPTER]
TIMEBASE=1/1000
START=16000
END=24000
title=Gamma Scene
META
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=640x360:r=24:d=24' -i "$OUT_DIR/chapters.txt" \
  -map 0:v:0 -map_metadata 1 -map_chapters 1 -c:v libx264 -preset ultrafast \
  -pix_fmt yuv420p -g 24 -an "$OUT_DIR/chaptered/Chaptered.mkv"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'color=c=0x2277cc:s=640x360:r=24:d=20' \
  -map 0:v:0 -c:v libx264 -preset ultrafast -tune stillimage \
  -pix_fmt yuv420p -g 24 -an "$OUT_DIR/plain/Plain.mkv"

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
export OKP_DEBUG_INTERACTIONS=1
export OKP_OPEN_SIDE_PANEL_ON_STARTUP=chapters
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false }
}
JSON

app_pid=""
stop_app() {
  [[ -n "$app_pid" ]] || return 0
  kill -TERM "$app_pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    kill -0 "$app_pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -KILL "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
}
trap stop_app EXIT

# Wait until the app log has a line containing every fixed string given.
wait_for_line() {
  local log="$1" timeout="$2"
  shift 2
  local deadline=$((SECONDS + timeout))
  while ((SECONDS < deadline)); do
    if python3 - "$log" "$@" <<'PY'
import sys
log, needles = sys.argv[1], sys.argv[2:]
try:
    lines = open(log, encoding="utf-8", errors="replace").read().splitlines()
except FileNotFoundError:
    raise SystemExit(1)
raise SystemExit(0 if any(all(n in line for n in needles) for line in lines) else 1)
PY
    then
      return 0
    fi
    kill -0 "$app_pid" 2>/dev/null || return 1
    sleep 0.2
  done
  return 1
}

# 1. Embedded chapters, then their cached frames.
"$BINARY" "$OUT_DIR/chaptered/Chaptered.mkv" >"$OUT_DIR/chaptered.log" 2>&1 &
app_pid=$!
# Frames arrive one by one; wait for the panel that carries the last chapter's.
wait_for_line "$OUT_DIR/chaptered.log" 40 'interaction: chapters-panel=' 'Gamma Scene' '/chapter-0002-' || true
stop_app

# The model can render before the window maps. Match the panel's last layout
# to the actual X11 size, including any initial fit to the video (#1201).
detect_point() {
  local id size
  id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
  [[ -n "$id" ]] || return 1
  size="$(LC_ALL=C xwininfo -id "$id" | awk '/Width:/ {w=$2} /Height:/ {h=$2} END {print w,h}')" || return 1
  python3 - "$OUT_DIR/plain.log" "$id" "$size" <<'PY'
import sys
from pathlib import Path

log, window_id, size = sys.argv[1:]
window = panel = {}
for line in Path(log).read_text(encoding="utf-8", errors="replace").splitlines():
    if line.startswith("interaction: geometry part=window "):
        window = dict(pair.split("=", 1) for pair in line.split()[2:] if "=" in pair)
    elif line.startswith("interaction: geometry part=side-panel "):
        panel = dict(pair.split("=", 1) for pair in line.split()[2:] if "=" in pair)
if not window or window.get("seq") != panel.get("seq") or panel.get("interactive") != "1":
    raise SystemExit(1)
scale = float(window["scale"])
width, height = (round(float(window[k]) * scale) for k in ("w", "h"))
if size != f"{width} {height}":
    raise SystemExit(1)
left, top, w, h = (float(panel["device-" + k]) for k in ("x", "y", "w", "h"))
# The Detect action is the second row below the tabs.
x, y = round(left + w / 2), round(top + 101 * scale)
if not (0 <= left <= x < min(left + w, width) and 0 <= top <= y < min(top + h, height)):
    raise SystemExit(1)
print(f"window={window_id} size={size} panel={left},{top},{w},{h} target={x},{y}", file=sys.stderr)
print(window_id, x, y)
PY
}

# 2. No chapters: the empty state and Detect chapters, then the honest no-engine status.
"$BINARY" "$OUT_DIR/plain/Plain.mkv" >"$OUT_DIR/plain.log" 2>&1 &
app_pid=$!
if wait_for_line "$OUT_DIR/plain.log" 40 'interaction: chapters-panel=' '"title":"Detect chapters"'; then
  deadline=$((SECONDS + 20))
  clicks=0
  while ((SECONDS < deadline && clicks < 3)) && kill -0 "$app_pid" 2>/dev/null; do
    if ! point="$(detect_point)"; then sleep 0.2; continue; fi
    read -r window_id x y <<<"$point"
    xdotool mousemove --window "$window_id" "$x" "$y"
    sleep 0.6
    # The window can finish fitting while the pointer wakes the chrome.
    if ! point="$(detect_point)"; then continue; fi
    read -r window_id x y <<<"$point"
    xdotool mousemove --window "$window_id" "$x" "$y" click 1
    clicks=$((clicks + 1))
    wait_for_line "$OUT_DIR/plain.log" 3 'interaction: chapter-detection=unavailable' && break
  done
  wait_for_line "$OUT_DIR/plain.log" 5 'interaction: chapters-panel=' "isn't available yet" || true
fi
stop_app
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import json
import sys
from pathlib import Path

out = Path(sys.argv[1])


def views(name):
    prefix = "interaction: chapters-panel="
    result = []
    for line in (out / name).read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith(prefix):
            result.append(json.loads(line[len(prefix):]))
    return result


failures = []
chaptered = [
    view for view in views("chaptered.log")
    if [row["title"] for row in view["chapters"]] == ["Alpha Scene", "Beta Scene", "Gamma Scene"]
]
if not chaptered:
    failures.append("the chaptered file's chapters never reached the panel")
else:
    first = chaptered[0]
    if first["chapters_heading"] != "CHAPTERS · 3":
        failures.append(f"chapters heading: {first['chapters_heading']!r}")
    if [row["time_label"] for row in first["chapters"]] != ["00:00", "00:08", "00:16"]:
        failures.append(f"chapter times: {[row['time_label'] for row in first['chapters']]}")
    if first["detection"] is not None or first["empty_message"] is not None:
        failures.append("a chaptered file showed detection or the empty state")
    if first["bookmarks_heading"] != "BOOKMARKS · 0":
        failures.append(f"bookmarks heading: {first['bookmarks_heading']!r}")
    with_frames = [
        view for view in chaptered
        if all(row["thumbnail"] and Path(row["thumbnail"]).is_file() for row in view["chapters"])
    ]
    if not with_frames:
        failures.append("cached chapter frames never attached as thumbnails")

plain = [
    view for view in views("plain.log")
    if not view["chapters"] and view["detection"] is not None
]
if not plain:
    failures.append("the chapterless file's panel never rendered")
else:
    first = plain[0]
    if first["empty_message"] != "No chapters in this media yet.":
        failures.append(f"empty state: {first['empty_message']!r}")
    if first["detection"] != {
        "heading": "SCENE DETECTION",
        "title": "Detect chapters",
        "subtitle": "Scan for scene changes in the background",
        "can_detect": True,
    }:
        failures.append(f"detect row: {first['detection']}")
    if first["markers"]:
        failures.append("a 20 s file got interval markers")
    log = (out / "plain.log").read_text(encoding="utf-8", errors="replace")
    if "interaction: chapter-detection=unavailable" not in log:
        failures.append("activating Detect chapters did not resolve")
    elif not any(
        view["detection"]["title"] == "Scene detection isn't available yet"
        and not view["detection"]["can_detect"]
        for view in plain
    ):
        failures.append("the panel never showed the honest no-engine status")

summary = out / "results.txt"
summary.write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("chapters panel smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  for log in chaptered plain; do
    [[ -f "$OUT_DIR/$log.log" ]] && { echo "--- $log log ---" >&2; grep -E 'interaction|panic|error' "$OUT_DIR/$log.log" | tail -30 >&2; }
  done
  exit 1
fi

tail -5 "$OUT_DIR/session.log"
