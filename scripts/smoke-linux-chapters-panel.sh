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

# 2. No chapters: the empty state and Detect chapters, then the honest no-engine status.
"$BINARY" "$OUT_DIR/plain/Plain.mkv" >"$OUT_DIR/plain.log" 2>&1 &
app_pid=$!
PLAIN_LOG="$OUT_DIR/plain.log"
if wait_for_line "$PLAIN_LOG" 40 'interaction: chapters-panel=' '"title":"Detect chapters"'; then
  window_id=""
  for _ in $(seq 1 80); do
    window_id="$(xdotool search --onlyvisible --name "OK Player" 2>/dev/null | head -n1 || true)"
    [[ -n "$window_id" ]] && break
    sleep 0.25
  done
  if [[ -n "$window_id" ]]; then
    # Geometry helpers: the shell republishes the whole window on every layout change,
    # so one sequence number is one consistent snapshot (#1201).
    newest_seq() {
      awk '
        index($0, "interaction: geometry part=window ") == 1 {
          for (i = 1; i <= NF; i++) { split($i, pair, "="); if (pair[1] == "seq") { seq = pair[2] } }
        }
        END { print seq }
      ' "$PLAIN_LOG"
    }
    geometry_field() {
      local part="$1" key="$2" want="${3:-}"
      awk -v part="$part" -v key="$key" -v want="$want" '
        index($0, "interaction: geometry part=" part " ") == 1 {
          seq = ""; found = ""
          for (i = 1; i <= NF; i++) {
            split($i, pair, "=")
            if (pair[1] == "seq") { seq = pair[2] }
            if (pair[1] == key) { found = pair[2] }
          }
          if (want == "" || seq == want) { value = found }
        }
        END { if (value == "" || value == "unknown") { print "" } else { printf "%.0f\n", value } }
      ' "$PLAIN_LOG"
    }
    wait_for_settled() {
      local last="" current="" stable=0
      for _ in $(seq 1 120); do
        current="$(newest_seq)"
        if [[ -n "$current" && "$current" == "$last" ]]; then
          stable=$((stable + 1))
          (( stable >= 6 )) && return 0
        else
          stable=0
        fi
        last="$current"
        sleep 0.2
      done
      return 1
    }
    # The fixture clip is 640x360; after fit-to-video the toplevel matches that size.
    wait_for_fitted_window() {
      local want_w=640 want_h=360
      for _ in $(seq 1 160); do
        local seq window_w window_h
        seq="$(newest_seq)"
        window_w="$(geometry_field window w "$seq")"
        window_h="$(geometry_field window h "$seq")"
        if [[ -n "$seq" && -n "$window_w" && -n "$window_h" ]] \
            && (( window_w >= want_w - 2 && window_w <= want_w + 2 && window_h >= want_h - 2 && window_h <= want_h + 2 )) \
            && [[ -n "$(geometry_field chapters-detect-0 w "$seq")" ]]; then
          wait_for_settled && return 0
        fi
        kill -0 "$app_pid" 2>/dev/null || return 1
        xdotool mousemove --window "$window_id" 40 40 >/dev/null 2>&1 || true
        sleep 0.2
      done
      return 1
    }
    detect_click_point() {
      python3 - "$PLAIN_LOG" <<'PY'
import sys
log = sys.argv[1]
window_seq = ""
planes = {}
for line in open(log, encoding="utf-8", errors="replace"):
    if not line.startswith("interaction: geometry "):
        continue
    tokens = dict(item.split("=", 1) for item in line.split()[2:] if "=" in item)
    part = tokens.get("part")
    if not part:
        continue
    seq = tokens.get("seq", "")
    if part == "window" and seq:
        window_seq = seq
        planes[part] = tokens
    elif window_seq and seq == window_seq:
        planes[part] = tokens
if not window_seq or "chapters-detect-0" not in planes:
    raise SystemExit(1)
row = planes["chapters-detect-0"]
try:
    x = float(row["local-x"])
    y = float(row["local-y"])
    w = float(row["w"])
    h = float(row["h"])
except (KeyError, ValueError):
    raise SystemExit(1)
if w <= 0 or h <= 0:
    raise SystemExit(1)
print(round(x + w / 2), round(y + h / 2))
PY
    }
    log_detect_click_failure() {
      local reason="$1" seq
      seq="$(newest_seq)"
      {
        echo "detect-chapters-click: $reason"
        echo "window_seq=$seq"
        echo "window=$(geometry_field window w "$seq")x$(geometry_field window h "$seq")"
        echo "side-panel=$(geometry_field side-panel x "$seq"),$(geometry_field side-panel y "$seq") $(geometry_field side-panel w "$seq")x$(geometry_field side-panel h "$seq")"
        echo "detect-row=$(geometry_field chapters-detect-0 local-x "$seq"),$(geometry_field chapters-detect-0 local-y "$seq") $(geometry_field chapters-detect-0 w "$seq")x$(geometry_field chapters-detect-0 h "$seq")"
      } >>"$OUT_DIR/plain-click-debug.txt"
    }
    if ! wait_for_fitted_window; then
      log_detect_click_failure "playback window never reached a settled 640x360 fit with a published Detect row"
    else
      activated=0
      for attempt in 1 2 3; do
        xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
        panel_x="$(geometry_field side-panel local-x "$(newest_seq)")"
        panel_y="$(geometry_field side-panel local-y "$(newest_seq)")"
        if [[ -n "$panel_x" && -n "$panel_y" ]]; then
          xdotool mousemove --window "$window_id" "$((panel_x + 40))" "$((panel_y + 40))" >/dev/null 2>&1 || true
        else
          xdotool mousemove --window "$window_id" 40 40 >/dev/null 2>&1 || true
        fi
        sleep 0.4
        if ! point="$(detect_click_point 2>"$OUT_DIR/plain-click-stderr.txt")"; then
          log_detect_click_failure "attempt $attempt: no current detect-row geometry ($(tr -d '\n' <"$OUT_DIR/plain-click-stderr.txt"))"
          continue
        fi
        # shellcheck disable=SC2086
        xdotool mousemove --window "$window_id" $point >/dev/null 2>&1 || true
        sleep 0.2
        # shellcheck disable=SC2086
        xdotool click 1
        echo "detect-chapters-click: attempt=$attempt point=$point window_seq=$(newest_seq)" >>"$OUT_DIR/plain-click-debug.txt"
        if wait_for_line "$PLAIN_LOG" 3 'interaction: chapter-detection=unavailable'; then
          activated=1
          break
        fi
      done
      if [[ "$activated" != 1 ]]; then
        log_detect_click_failure "chapter-detection=unavailable never appeared after three aimed clicks"
      fi
    fi
    wait_for_line "$PLAIN_LOG" 5 'interaction: chapters-panel=' "isn't available yet" || true
  fi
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
        debug = (out / "plain-click-debug.txt")
        detail = ""
        if debug.is_file():
            detail = f" ({debug.read_text(encoding='utf-8', errors='replace').strip()})"
        failures.append(f"activating Detect chapters did not resolve{detail}")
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
