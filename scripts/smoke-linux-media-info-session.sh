#!/usr/bin/env bash
# Media Information through the session's sheet, end to end (#993).
#
# Plays a real file (video, two audio tracks, one subtitle track) under a virtual
# display and opens Media Information with its keyboard shortcut. The app prints the
# sheet the window rendered as JSON on stderr (`OKP_DEBUG_INTERACTIONS`), so the check
# reads what the real engine reported through the session's projection: the title, the
# stream sections without the path row, the counted track groups, the grouped Stats tab
# and the Copy all text.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-media-info-session-smoke}"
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
printf '1\n00:00:00,000 --> 00:00:30,000\nSmoke caption\n' >"$OUT_DIR/media/captions.srt"
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i 'testsrc=s=320x180:r=24:d=30' \
  -f lavfi -i 'sine=frequency=440:duration=30' \
  -f lavfi -i 'sine=frequency=660:duration=30' \
  -i "$OUT_DIR/media/captions.srt" \
  -map 0:v:0 -map 1:a:0 -map 2:a:0 -map 3:s:0 \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 24 \
  -c:a aac -c:s srt \
  -metadata:s:a:0 language=eng -metadata:s:a:1 language=deu -metadata:s:s:0 language=eng \
  "$OUT_DIR/media/Info Source.mkv"

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$ROOT/scripts/smoke-wait.sh" \
  >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
source "$3"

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
export OKP_DEBUG_PLAYLIST_SMOKE=1
export XDG_RUNTIME_DIR="$OUT_DIR/runtime"
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
# CI runners have no sound card: the null audio output plays in real time without one.
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false, "repeat": "off", "shuffle": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" }
}
JSON

LOG="$OUT_DIR/app.log"
"$BINARY" "$OUT_DIR/media/Info Source.mkv" >"$LOG" 2>&1 &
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

smoke_wait "the film is loaded" "$app_pid" smoke_file_has "$LOG" 'playlist-smoke: file-loaded'
window_id="$(xdotool search --name "OK Player" | head -n1)"
# The engine reports its streams and a few statistics samples after that, and says so nowhere.
sleep 4
xdotool windowfocus --sync "$window_id" 2>/dev/null || xdotool windowfocus "$window_id" || true
xdotool key --clearmodifiers i
# What the log has is judged below, also when this did not come.
within 15 smoke_wait "the media information" "$app_pid" smoke_file_has "$LOG" 'interaction: media-info-sheet=' || true
sleep 0.5
stop_app
trap - EXIT

python3 - "$OUT_DIR" <<'PY'
import json
import sys
from pathlib import Path

out = Path(sys.argv[1])
log = (out / "app.log").read_text(encoding="utf-8", errors="replace").splitlines()
sheets = [
    json.loads(line.split("=", 1)[1])
    for line in log
    if line.startswith("interaction: media-info-sheet=")
]
failures = []
if len(sheets) != 1:
    failures.append(f"expected one rendered sheet, got {len(sheets)}")
else:
    sheet = sheets[0]
    if "Info Source" not in sheet["title"]:
        failures.append(f"title: {sheet['title']!r}")
    if not (sheet.get("path") or "").endswith("/media/Info Source.mkv"):
        failures.append(f"footer path: {sheet.get('path')!r}")
    titles = [section["title"] for section in sheet["streams"]]
    if "Video" not in titles or "Playback" in titles:
        failures.append(f"stream sections: {titles}")
    labels = [row["label"] for section in sheet["streams"] for row in section["rows"]]
    if "Path" in labels:
        failures.append("the Streams tab shows the path row")
    groups = [(group["kind"], group["title"]) for group in sheet["track_groups"]]
    if groups != [("audio", "Audio · 2 tracks"), ("subtitle", "Subtitle · 1 track")]:
        failures.append(f"track groups: {groups}")
    else:
        audio = sheet["track_groups"][0]["tracks"]
        selected = [track for track in audio if track["selected"]]
        if len(selected) != 1 or selected[0]["badge"] not in ("ON", "DEFAULT"):
            failures.append(f"audio selection: {audio}")
        if [track["id_label"] for track in audio] != ["#0:1", "#0:2"]:
            failures.append(f"audio ids: {[track['id_label'] for track in audio]}")
    allowed = {"Decode · Render", "Live · Performance", "Display · Output"}
    stats = [section["title"] for section in sheet["stats"]]
    if not stats or not set(stats) <= allowed:
        failures.append(f"stats sections: {stats} (empty: {sheet['stats_empty']!r})")
    if sheet["streams_empty"] is not None:
        failures.append(f"streams marked empty: {sheet['streams_empty']!r}")
    copy = sheet["clipboard_text"].splitlines()
    if copy[:1] != ["OK Player Media Information"] or "Platform: Linux GTK4 / libmpv" not in copy:
        failures.append(f"copy header: {copy[:4]}")
    if "Tracks" not in copy or not any(line.startswith("Audio #2:") for line in copy):
        failures.append("copy text lacks the track list")

(out / "results.txt").write_text("\n".join(failures) + "\n" if failures else "pass\n", encoding="utf-8")
if failures:
    print("\n".join(failures), file=sys.stderr)
    raise SystemExit(1)
print("media info session smoke: pass")
PY
SMOKE
then
  echo "--- session log ---" >&2
  tail -60 "$OUT_DIR/session.log" >&2
  [[ -f "$OUT_DIR/app.log" ]] && { echo "--- app log ---" >&2; grep -E 'media-info|Media information|panic|rror' "$OUT_DIR/app.log" | tail -30 >&2; }
  exit 1
fi

tail -5 "$OUT_DIR/session.log"
