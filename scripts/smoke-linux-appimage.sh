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
#
# OKP_SMOKE_QUALITY=software|hardware adds a third step, after the two above: over the next 8 s
# the clip's new frames and the sound the player sends to a PulseAudio null sink are measured
# and judged by playback-quality.py. The clip has to come from smoke-linux-playback-quality.sh,
# which runs this mode and its negative controls:
#   OKP_SMOKE_CONTROL=muted    mutes the player's stream in the sound server;
#   OKP_SMOKE_CONTROL=stalled  stops the player's process for 1 s inside the window.
# "software" renders and decodes on the CPU like the steps above. "hardware" uses the GPU of
# OKP_SMOKE_RENDER_NODE and also requires hardware decoding and a bounded CPU use.
set -euo pipefail

image="$(realpath "${1:?usage: smoke-linux-appimage.sh <AppImage> <video> <evidence-dir>}")"
media="$(realpath "${2:?Expected a video file}")"
evidence="$(realpath -m "${3:?Expected an evidence directory}")"
mkdir -p "$evidence"
work="$(mktemp -d)"
sway_pid=
pulse_pid=
quality="${OKP_SMOKE_QUALITY:-}"
case "$quality" in
  ""|software|hardware) ;;
  *) echo "OKP_SMOKE_QUALITY must be software or hardware, not $quality" >&2; exit 2 ;;
esac
cleanup() {
  if [[ -n "$pulse_pid" ]]; then
    kill "$pulse_pid" 2>/dev/null || true
    wait "$pulse_pid" 2>/dev/null || true
  fi
  if [[ -n "$sway_pid" ]]; then
    kill "$sway_pid" 2>/dev/null || true
    wait "$sway_pid" 2>/dev/null || true
  fi
  if command -v fusermount3 >/dev/null; then
    for mount in "$work/runtime/doc" "$work/runtime/gvfs"; do
      fusermount3 -uz "$mount" 2>/dev/null || true
    done
  fi
  # The player may still be writing its state while it closes; that is no verdict on playback.
  for (( attempt=1; attempt<=40; attempt++ )); do
    if rm -rf -- "$work" 2>/dev/null; then return; fi
    sleep 0.25
  done
  echo "Could not remove $work" >&2
}
trap cleanup EXIT
export XDG_RUNTIME_DIR="$work/runtime" WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=pixman
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data"
export XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state"
export TMPDIR="$work" APPIMAGE_EXTRACT_AND_RUN=1 GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1
export GSK_RENDERER=gl OKP_PRESENT_LOG="$work/presentation.jsonl" GTK_USE_PORTAL=0 GIO_USE_VFS=local
export OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_VIDEO_BACKEND=gtk
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE OKP_DISABLE_MPRIS
if [[ "$quality" == hardware ]]; then
  unset LIBGL_ALWAYS_SOFTWARE
  export WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE="${OKP_SMOKE_RENDER_NODE:?}"
fi
install -d -m700 "$XDG_RUNTIME_DIR"
# The player fills the output. llvmpipe's work grows with it, and at 1280x800 it starved the sound
# on two cores; the software quality clip gets an output of about its own size.
output=1280x800
case "$quality" in
  software) output=640x400 ;;
  hardware) output=3840x2160@60Hz ;;
esac
printf 'xwayland disable\noutput HEADLESS-1 mode %s\n' "$output" >"$work/sway.conf"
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

if [[ -n "$quality" ]]; then
  # A sound server of its own with a null sink: the player opens its normal PulseAudio output,
  # and the sink's monitor gives back the samples the player sent. Without the desktop's D-Bus:
  # a second server on one bus gives up because the first owns the name.
  export OKP_PLAYBACK_QUALITY="$(dirname "$(realpath "$0")")/playback-quality.py"
  export PULSE_RUNTIME_PATH="$work/pulse" PULSE_SERVER="unix:$work/pulse/native"
  unset PULSE_SINK PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR
  install -d -m700 "$PULSE_RUNTIME_PATH"
  DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus" \
    pulseaudio -n --daemonize=no --use-pid-file=no --exit-idle-time=-1 --realtime=no \
    --high-priority=no --disable-shm=yes --log-target=stderr \
    -L "module-native-protocol-unix socket=$work/pulse/native auth-anonymous=1 auth-cookie-enabled=0" \
    -L "module-null-sink sink_name=okp_smoke format=s16le rate=48000 channels=2" \
    >"$evidence/pulseaudio.log" 2>&1 &
  pulse_pid=$!
  sink=
  for (( attempt=1; attempt<=50; attempt++ )); do
    sink="$(pactl list short sinks 2>/dev/null || true)"
    if [[ "$sink" == *okp_smoke* ]]; then break; fi
    sleep 0.2
  done
  [[ "$sink" == *okp_smoke* ]] || { echo "The test sound server did not start"; exit 1; }
fi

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

# 3. Quality: the frames and the sound of the same window.
measure_quality() {
  local seconds=8 player recorder skip=0 since until ticks_before ticks_after cpu
  local capture="$evidence/audio-s16le-48000-stereo.raw" result=0
  local -a limits
  # The AppImage's runtime is the child of this shell; the window belongs to the player.
  player="$(swaymsg -t get_tree -r | jq -er '
    first(.. | objects | select(.app_id? == "com.befeast.okplayer") | .pid)')"
  cpu_ticks() { sed 's/^.*) //' "/proc/$player/stat" | awk '{ print $12 + $13 }'; }

  if [[ "${OKP_SMOKE_CONTROL:-}" == muted ]]; then
    pactl list short sink-inputs | cut -f1 | while read -r stream; do
      pactl set-sink-input-mute "$stream" 1
    done
    echo "control: the player's sound is muted"
  fi
  parec --device=okp_smoke.monitor --raw --format=s16le --rate=48000 --channels=2 \
    --latency-msec=50 >"$capture" 2>"$evidence/parec.log" &
  recorder=$!
  for (( attempt=1; attempt<=50; attempt++ )); do
    skip="$(stat -c %s "$capture")"
    if (( skip >= 96000 )); then break; fi
    sleep 0.1
  done

  ticks_before="$(cpu_ticks)"
  since="$(monotonic_ns)"
  if [[ "${OKP_SMOKE_CONTROL:-}" == stalled ]]; then
    sleep 3
    kill -STOP "$player"
    sleep 1
    kill -CONT "$player"
    echo "control: the player was stopped for 1 s"
    sleep $(( seconds - 4 ))
  else
    sleep "$seconds"
  fi
  until="$(monotonic_ns)"
  ticks_after="$(cpu_ticks)"
  # The rest of the sound, and the frames still in the log writer's 1 s batch.
  sleep 1.5
  kill "$recorder"
  wait "$recorder" 2>/dev/null || true
  keep_presentation_log
  cpu="$(awk -v t=$(( ticks_after - ticks_before )) -v hz="$(getconf CLK_TCK)" 'BEGIN { print t / hz }')"

  if [[ "$OKP_SMOKE_QUALITY" == hardware ]]; then
    limits=(--min-fps 57 --max-gap-ms 100 --require-hwdec --max-cpu-cores 1.5)
  else
    limits=(--min-fps 45 --max-gap-ms 300)
  fi
  {
    python3 "$OKP_PLAYBACK_QUALITY" video "$evidence/presentation.jsonl" "$since" "$until" \
      --source-fps 60 --cpu-seconds "$cpu" "${limits[@]}" || result=1
    python3 "$OKP_PLAYBACK_QUALITY" audio "$capture" --seconds "$seconds" --skip-bytes "$skip" ||
      result=1
  } >"$evidence/quality.txt"
  cat "$evidence/quality.txt"
  return "$result"
}
if [[ -n "${OKP_SMOKE_QUALITY:-}" ]] && ! measure_quality; then
  echo "Playback quality ($OKP_SMOKE_QUALITY) FAILED: $(grep -E '^(video|audio): ' "$evidence/quality.txt" | paste -sd ';')"
  exit 1
fi
geometry="$(swaymsg -t get_tree -r | jq -er '
  first(.. | objects | select(.app_id? == "com.befeast.okplayer") | .rect)
  | "\(.x),\(.y) \(.width)x\(.height)"')"
grim -g "$geometry" "$evidence/playback.png"
echo "Observed $warmup warm-up and $steady steady-state video frames at distinct playback positions"
SMOKE
