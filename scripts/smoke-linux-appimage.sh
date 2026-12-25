#!/usr/bin/env bash
# Launch the packaged AppImage in its own compositor and D-Bus session and prove that the video
# surface follows playback.
#
# Playback has OKP_SMOKE_START_DEADLINE_S seconds (default 60) to begin. That is no measure of the
# player: every launch unpacks the AppImage, and on an overheated builder 11 s went by before its
# first line and 21 s more before the first position.
#
# Proof, after MPRIS reports Playing at a position > 0:
#   1. warm-up: within OKP_SMOKE_SURFACE_DEADLINE_S seconds (default 30) the GtkGLArea renders
#      three frames, each at a different playback position (the time_pos the render saw);
#   2. steady state: over the next 4 s the MPRIS position advances by >= 1 s AND the surface
#      renders >= 6 more frames at different playback positions inside that same window. These
#      are the rates of the original 2 s sample (0.5 s, 3 frames); the longer window keeps one
#      UI stall of a starved software-GL builder from deciding the run (#1083).
# Only renders that start after playback was observed count, and repaints of one position count
# once, so a surface that keeps redrawing a frozen picture fails. Step 1 is a bounded wait, not
# a fixed sample: with software GL (llvmpipe) on a loaded builder the first two GSK paints
# compile shaders and take 1-3 s each (#1083), after which the surface runs at its frame rate.
#
# Negative control: OKP_SMOKE_CONTROL=paused pauses playback through MPRIS before the
# measurement. The surface keeps repainting, but never at a new position, so the smoke must
# fail with "Expected video frames". The release gate runs it and requires that failure.
# OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS additionally bounds time between GTK state polls after warm-up.
# OKP_SMOKE_CONTROL=main-loop-block injects a 2 s GTK thread delay after warm-up to test that check.
set -euo pipefail

image="$(realpath "${1:?usage: smoke-linux-appimage.sh <AppImage> <video> <evidence-dir>}")"
media="$(realpath "${2:?Expected a video file}")"
evidence="$(realpath -m "${3:?Expected an evidence directory}")"
mkdir -p "$evidence"
work="$(mktemp -d)"
sway_pid=
cleanup() {
  if [[ -n "$sway_pid" ]]; then
    kill "$sway_pid" 2>/dev/null || true
    wait "$sway_pid" 2>/dev/null || true
  fi
  if command -v fusermount3 >/dev/null; then
    for mount in "$work/runtime/doc" "$work/runtime/gvfs"; do
      fusermount3 -uz "$mount" 2>/dev/null || true
    done
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
export XDG_RUNTIME_DIR="$work/runtime" WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=pixman
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data"
export XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state"
export TMPDIR="$work" APPIMAGE_EXTRACT_AND_RUN=1 GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1
export GSK_RENDERER=gl OKP_PRESENT_LOG="$work/presentation.jsonl" GTK_USE_PORTAL=0 GIO_USE_VFS=local
export OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_VIDEO_BACKEND=gtk
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE OKP_DISABLE_MPRIS
install -d -m700 "$XDG_RUNTIME_DIR"
printf 'xwayland disable\noutput HEADLESS-1 mode 1280x800\n' >"$work/sway.conf"
sway --unsupported-gpu -c "$work/sway.conf" >"$evidence/sway.log" 2>&1 &
sway_pid=$!
for (( attempt=1; attempt<=40; attempt++ )); do
  wayland=("$XDG_RUNTIME_DIR"/wayland-[0-9]*)
  sway_socket=("$XDG_RUNTIME_DIR"/sway-ipc.*.sock)
  if [[ -S "${wayland[0]}" && -S "${sway_socket[0]}" ]]; then break; fi
  sleep 0.2
done
[[ -S "${wayland[0]}" && -S "${sway_socket[0]}" ]]
export WAYLAND_DISPLAY="${wayland[0]##*/}" SWAYSOCK="${sway_socket[0]}"

# Distinct playback positions the GLArea rendered at, among renders that started at or after
# the CLOCK_MONOTONIC instant argv[2] (and before argv[3], when given). A render counts once
# it has presented a non-empty target; an unfinished trailing line is ignored.
cat >"$work/surface-frames.py" <<'PY'
import json
import sys
from pathlib import Path

log, since = sys.argv[1], int(sys.argv[2])
until = int(sys.argv[3]) if len(sys.argv) > 3 and sys.argv[3] else None
try:
    lines = Path(log).read_bytes().splitlines(keepends=True)
except FileNotFoundError:
    lines = []
entry = None
positions = set()
for line in lines:
    if not line.endswith(b"\n"):
        break
    event = json.loads(line)
    if event.get("event") == "gtk-render-timing" and event.get("phase") == "render-entry":
        entry = event
    elif (event.get("event") == "present" and event.get("boundary") == "gtk-glarea-render"
          and event["width"] > 0 and event["height"] > 0 and entry is not None):
        started = entry["monotonic_ns"]
        position = entry["details"].get("time_pos")
        if position is not None and started >= since and (until is None or started < until):
            positions.add(round(position, 3))
        entry = None
print(len(positions))
PY
export OKP_SURFACE_FRAMES="$work/surface-frames.py"

if [[ "${OKP_SMOKE_CONTROL:-}" == main-loop-block ]]; then
  cc -shared -fPIC "$(dirname "$0")/tests/gtk-main-loop-block.c" -ldl -o "$work/main-loop-block.so"
  export OKP_SMOKE_BLOCK_PRELOAD="$work/main-loop-block.so" OKP_SMOKE_BLOCK_ARM="$work/arm-main-loop-block"
  export OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS="${OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS:-1000}"
fi

dbus-run-session -- bash -s -- "$image" "$media" "$evidence" <<'SMOKE'
set -euo pipefail
image=$1 media=$2 evidence=$3
deadline_s=${OKP_SMOKE_SURFACE_DEADLINE_S:-30}
LD_PRELOAD="${OKP_SMOKE_BLOCK_PRELOAD:-${LD_PRELOAD:-}}" "$image" "$media" >"$evidence/app.log" 2>&1 &
app_pid=$!
trap 'swaymsg -q "[app_id=com.befeast.okplayer] kill" 2>/dev/null || true; kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true' EXIT

property() {
  gdbus call --session --timeout 2 --dest org.mpris.MediaPlayer2.okplayer \
    --object-path /org/mpris/MediaPlayer2 --method org.freedesktop.DBus.Properties.Get \
    org.mpris.MediaPlayer2.Player "$1"
}

position() {
  property Position | sed -n 's/^(<int64 \([0-9][0-9]*\)>,)$/\1/p'
}

monotonic_ns() {
  python3 -c 'import time; print(time.monotonic_ns())'
}

surface_frames() {
  python3 "$OKP_SURFACE_FRAMES" "$OKP_PRESENT_LOG" "$@"
}

keep_presentation_log() {
  cp "$OKP_PRESENT_LOG" "$evidence/presentation.jsonl" 2>/dev/null || true
}

first=
start_deadline_s=${OKP_SMOKE_START_DEADLINE_S:-60}
start_wait=$SECONDS
while (( SECONDS - start_wait < start_deadline_s )); do
  if ! kill -0 "$app_pid" 2>/dev/null; then
    echo "The player ended before playback began, after $(( SECONDS - start_wait )) s"
    exit 1
  fi
  first="$(position 2>/dev/null || true)"
  if [[ -n "$first" && "$first" -gt 0 ]]; then break; fi
  sleep 0.5
done
if [[ -z "$first" || "$first" -le 0 ]]; then
  echo "Expected playback to begin within $start_deadline_s s, the position is ${first:-not known}"
  exit 1
fi
[[ "$(property PlaybackStatus)" == "(<'Playing'>,)" ]]
if [[ "${OKP_SMOKE_CONTROL:-}" == paused ]]; then
  gdbus call --session --timeout 2 --dest org.mpris.MediaPlayer2.okplayer \
    --object-path /org/mpris/MediaPlayer2 --method org.mpris.MediaPlayer2.Player.Pause >/dev/null
  for (( attempt=1; attempt<=20; attempt++ )); do
    [[ "$(property PlaybackStatus)" == "(<'Paused'>,)" ]] && break
    sleep 0.25
  done
  [[ "$(property PlaybackStatus)" == "(<'Paused'>,)" ]]
  echo "control: playback paused before the measurement" | tee "$evidence/control.txt"
fi
playing_since="$(monotonic_ns)"

# 1. Warm-up: a bounded wait for the surface to render at three playback positions.
warmup_started=$SECONDS
warmup=0
while (( SECONDS - warmup_started < deadline_s )); do
  kill -0 "$app_pid"
  warmup="$(surface_frames "$playing_since")"
  [[ "$warmup" =~ ^[0-9]+$ ]] || warmup=0
  (( warmup >= 3 )) && break
  sleep 0.25
done
warmup_s=$(( SECONDS - warmup_started ))
if (( warmup < 3 )); then
  keep_presentation_log
  echo "Expected video frames on the GTK surface, observed $warmup within $deadline_s s"
  exit 1
fi

# 2. Steady state: playback and the surface both advance over the same 4 s.
window_start="$(monotonic_ns)"
start_position="$(position)"
if [[ -n "${OKP_SMOKE_BLOCK_ARM:-}" ]]; then
  touch "$OKP_SMOKE_BLOCK_ARM"
fi
sleep 4
end_position="$(position)"
window_end="$(monotonic_ns)"
# Renders inside the window reach the log within the writer's 1 s cadence.
sleep 1.5
steady="$(surface_frames "$window_start" "$window_end")"
[[ "$steady" =~ ^[0-9]+$ ]] || steady=0
keep_presentation_log
printf 'position_us_start=%s\nposition_us_end=%s\nwarmup_frames=%s\nwarmup_s=%s\nsteady_frames=%s\n' \
  "$start_position" "$end_position" "$warmup" "$warmup_s" "$steady" | tee "$evidence/playback.txt"
if [[ -n "${OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS:-}" ]]; then
  python3 - "$evidence/presentation.jsonl" "$window_start" "$window_end"     "$OKP_SMOKE_MAX_MAIN_LOOP_GAP_MS" <<'PYTHON' | tee "$evidence/main-loop.txt"
import json
import sys
from pathlib import Path

log, start, end, limit = sys.argv[1:]
start, end, limit = int(start), int(end), int(limit)
# "playback" is sampled on the GTK state poll. Require these ticks even if no
# explicit state-poll-gap record made it out of a wedged application's log.
ticks = {start, end}
for line in Path(log).read_bytes().splitlines(keepends=True):
    if not line.endswith(b"\n"):
        break
    event = json.loads(line)
    if event.get("event") == "playback" and start < event["monotonic_ns"] < end:
        ticks.add(event["monotonic_ns"])
ticks = sorted(ticks)
longest_ms = max(b - a for a, b in zip(ticks, ticks[1:])) / 1_000_000
print(f"longest_gtk_poll_gap_ms={longest_ms:.1f}")
if longest_ms > limit:
    sys.exit(f"GTK main-loop poll gap was {longest_ms:.1f} ms, limit {limit} ms")
PYTHON
fi
if (( end_position - start_position < 1000000 )); then
  echo "Expected playback to advance by 1 s in 4 s, it advanced $(( (end_position - start_position) / 1000 )) ms"
  exit 1
fi
if (( steady < 6 )); then
  echo "Expected video frames on the GTK surface while playback advanced, observed $steady in 4 s"
  exit 1
fi
geometry="$(swaymsg -t get_tree -r | jq -er '
  first(.. | objects | select(.app_id? == "com.befeast.okplayer") | .rect)
  | "\(.x),\(.y) \(.width)x\(.height)"')"
grim -g "$geometry" "$evidence/playback.png"
echo "Observed $warmup warm-up and $steady steady-state video frames at distinct playback positions"
SMOKE
