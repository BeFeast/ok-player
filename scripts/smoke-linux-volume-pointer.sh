#!/usr/bin/env bash
# Real-pointer check that the volume thumb sits under the cursor (#1183).
#
# Drives the GTK volume capsule with xdotool under Xvfb and reads the geometry the
# app publishes on `interaction: volume-pointer` lines (OKP_DEBUG_INTERACTIONS):
# pointer, GTK thumb centre and drawn fill end, all in track coordinates. Every
# step must keep the thumb centre and the fill end within TOLERANCE px of the
# pointer: trough clicks, a press on the thumb away from its centre, a
# press-and-hold drag (GTK's long-press fine-tune mode) and a quick drag.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-volume-pointer}"
FIXTURE="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"
TOLERANCE="${OKP_VOLUME_POINTER_TOLERANCE:-1.5}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo awk gdbus; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

if [[ "$BINARY" == */* && "$BINARY" != /* ]]; then
  BINARY="$ROOT/$BINARY"
elif [[ "$BINARY" != */* ]]; then
  BINARY="$(command -v "$BINARY")"
fi
if [[ ! -x "$BINARY" ]]; then
  echo "Player binary is not executable: $BINARY" >&2
  exit 127
fi
if [[ ! -f "$FIXTURE" ]]; then
  echo "Missing media fixture: $FIXTURE" >&2
  exit 127
fi

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/config/ok-player" "$OUT_DIR/state"
cat >"$OUT_DIR/config/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "volume": 78.0 },
  "updates": { "auto_check": false }
}
JSON

LOG="$OUT_DIR/app.log"
REPORT="$OUT_DIR/pointer-results.txt"
: >"$REPORT"

set +e
xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp -extension GLX' \
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" "$LOG" "$REPORT" "$TOLERANCE" \
  >"$LOG" 2>&1 <<'POINTER'
set -euo pipefail
BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
LOG="$4"
REPORT="$5"
TOLERANCE="$6"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export OKP_PLAYBACK_FRAME_PREVIEW=light
export OKP_DEBUG_INTERACTIONS=1
export OKP_FIXED_VIEWPORT_SMOKE=1
export OKP_SKIP_UPDATE_CHECK=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1

stop_process() {
  local pid="$1"
  [[ -n "$pid" ]] || return 0
  kill "$pid" 2>/dev/null || true
  for _ in {1..20}; do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.05
  done
  if kill -0 "$pid" 2>/dev/null; then
    kill -KILL "$pid" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
}
cleanup() {
  xdotool mouseup 1 >/dev/null 2>&1 || true
  stop_process "${app_pid:-}"
  stop_process "${wm_pid:-}"
}
trap cleanup EXIT

xfwm4 --sm-client-disable >/dev/null 2>&1 &
wm_pid=$!
"$BINARY" "$FIXTURE" &
app_pid=$!

window_id=""
for _ in {1..24}; do
  window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | tail -n1 || true)"
  [[ -n "$window_id" ]] && break
  sleep 0.5
done
if [[ -z "$window_id" ]]; then
  echo "main window did not appear" >&2
  exit 1
fi
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
sleep 1
# Hold the frame with MPRIS Pause rather than the Space toggle: the fixture lasts a
# few seconds, and if it plays out the player returns to Welcome and the OSC goes.
paused=""
for _ in {1..40}; do
  if gdbus call --session --dest org.mpris.MediaPlayer2.okplayer \
    --object-path /org/mpris/MediaPlayer2 \
    --method org.mpris.MediaPlayer2.Player.Pause >/dev/null 2>&1; then
    status="$(gdbus call --session --dest org.mpris.MediaPlayer2.okplayer \
      --object-path /org/mpris/MediaPlayer2 \
      --method org.freedesktop.DBus.Properties.Get \
      org.mpris.MediaPlayer2.Player PlaybackStatus 2>/dev/null || true)"
    if [[ "$status" == *Paused* ]]; then
      paused=1
      break
    fi
  fi
  sleep 0.25
done
if [[ -z "$paused" ]]; then
  echo "playback never reported Paused over MPRIS" >&2
  exit 1
fi
sleep 0.5

failures=0

# Last published geometry line for a phase, written after `marker`. The app writes a line in
# pieces, so one without its last field is still being written: leave it for the next look.
last_line() {
  local phase="$1" marker="$2"
  tail -n +"$marker" "$LOG" |
    grep -E "interaction: volume-pointer phase=$phase .* track-width=[0-9]+$" | tail -n1 || true
}
field() {
  sed -E "s/.* $2=([-0-9.]+).*/\1/" <<<"$1"
}
line_count() {
  wc -l <"$LOG"
}

# Assert the latest `phase` line after `marker` keeps the thumb and fill under the pointer.
# A busy CI machine answers a click more than a second late, so wait up to ten.
check() {
  local label="$1" phase="$2" marker="$3" line=""
  for _ in {1..200}; do
    line="$(last_line "$phase" "$marker")"
    [[ -n "$line" ]] && break
    sleep 0.05
  done
  if [[ -z "$line" ]]; then
    echo "$label: no volume-pointer $phase line" | tee -a "$REPORT" >&2
    failures=$((failures + 1))
    return 0
  fi
  local pointer thumb fill level
  pointer="$(field "$line" pointer)"
  thumb="$(field "$line" thumb-center)"
  fill="$(field "$line" fill-end)"
  level="$(field "$line" level)"
  if awk -v p="$pointer" -v t="$thumb" -v f="$fill" -v tol="$TOLERANCE" \
    'function abs(v) { return v < 0 ? -v : v }
     BEGIN { exit !(abs(t - p) <= tol && abs(f - t) <= tol) }'; then
    printf 'PASS %s: pointer=%s thumb-center=%s fill-end=%s level=%s\n' \
      "$label" "$pointer" "$thumb" "$fill" "$level" >>"$REPORT"
  else
    printf 'FAIL %s: pointer=%s thumb-center=%s fill-end=%s level=%s (tolerance %spx)\n' \
      "$label" "$pointer" "$thumb" "$fill" "$level" "$TOLERANCE" | tee -a "$REPORT" >&2
    failures=$((failures + 1))
  fi
}

# Read the speaker button's settled geometry published under OKP_DEBUG_INTERACTIONS
# rather than hardcoding window coordinates.
speaker_line=""
for _ in {1..40}; do
  speaker_line="$(grep 'interaction: geometry part=osc-volume-0 ' "$LOG" | tail -n1 || true)"
  [[ -n "$speaker_line" ]] && break
  sleep 0.1
done
if [[ -z "$speaker_line" ]]; then
  echo "the volume button never published its geometry" >&2
  exit 1
fi
SPEAKER_X="$(awk -v x="$(field "$speaker_line" local-x)" -v w="$(field "$speaker_line" w)" \
  'BEGIN { printf "%d", x + w / 2 + 0.5 }')"
SPEAKER_Y="$(awk -v y="$(field "$speaker_line" local-y)" -v h="$(field "$speaker_line" h)" \
  'BEGIN { printf "%d", y + h / 2 + 0.5 }')"

open_capsule() {
  xdotool mousemove --sync --window "$window_id" 100 100
  sleep 0.4
  xdotool mousemove --sync --window "$window_id" "$SPEAKER_X" "$SPEAKER_Y"
}

# The app publishes where the capsule track sits in the window once the popup is open.
track_marker="$(( $(line_count) + 1 ))"
open_capsule
track_line=""
for _ in {1..40}; do
  track_line="$(tail -n +"$track_marker" "$LOG" | grep -E 'interaction: volume-track .* height=[0-9]+$' | tail -n1 || true)"
  [[ -n "$track_line" ]] && break
  sleep 0.1
done
if [[ -z "$track_line" ]]; then
  echo "the volume capsule never published its track position" >&2
  exit 1
fi
origin="$(awk -v x="$(field "$track_line" window-x)" 'BEGIN { printf "%d", x + 0.5 }')"
TRACK_Y="$(awk -v y="$(field "$track_line" window-y)" -v h="$(field "$track_line" height)" \
  'BEGIN { printf "%d", y + h / 2 + 0.5 }')"
printf 'track: origin-window-x=%s centre-window-y=%s (%s)\n' "$origin" "$TRACK_Y" "$track_line" >>"$REPORT"

# Walk the pointer smoothly from the speaker button up across the gap and into the
# popup capsule (#1216). Under Xvfb + xfwm4, a single warp straight from the speaker
# button onto the non-autohide GtkPopover delivers EnterNotify without a follow-up
# MotionNotify inside the popup, so GTK routes the first click to the parent window
# and the hover-grace timer closes the capsule.
enter_capsule() {
  local steps=5 step y
  for step in $(seq 1 "$steps"); do
    y="$(( SPEAKER_Y + (TRACK_Y - SPEAKER_Y) * step / steps ))"
    xdotool mousemove --sync --window "$window_id" "$SPEAKER_X" "$y"
    sleep 0.02
  done
}
enter_capsule

aim() {
  xdotool mousemove --sync --window "$window_id" "$((origin + $1))" "$TRACK_Y"
  sleep 0.1
}

for track_x in 14 30 55 80 104; do
  aim "$track_x"
  marker="$(( $(line_count) + 1 ))"
  xdotool click 1
  sleep 0.3
  check "trough-click-$track_x" release "$marker"
done

# Press on the thumb 5px right of its centre: the thumb must come to the cursor.
latest="$(last_line release 1)"
thumb_x="$(awk -v t="$(field "$latest" thumb-center)" 'BEGIN { printf "%d", t + 0.5 }')"
aim "$((thumb_x + 5))"
marker="$(( $(line_count) + 1 ))"
xdotool click 1
sleep 0.3
check "thumb-off-centre-press" release "$marker"

# Press and hold before moving (GTK enters long-press fine-tune), then drag right.
aim 30
xdotool mousedown 1
sleep 0.9
for track_x in 45 60 75 90 105; do
  marker="$(( $(line_count) + 1 ))"
  xdotool mousemove --sync --window "$window_id" "$((origin + track_x))" "$TRACK_Y"
  sleep 0.3
  check "hold-drag-$track_x" drag "$marker"
done
xdotool mouseup 1
sleep 0.3

# A quick drag from the right end back to the left.
aim 100
xdotool mousedown 1
for track_x in 80 60 40 20; do
  marker="$(( $(line_count) + 1 ))"
  xdotool mousemove --sync --window "$window_id" "$((origin + track_x))" "$TRACK_Y"
  sleep 0.3
  check "quick-drag-$track_x" drag "$marker"
done
xdotool mouseup 1
sleep 0.3

if ((failures > 0)); then
  echo "$failures volume pointer step(s) left the thumb away from the cursor" >&2
  exit 1
fi
POINTER
status=$?
set -e

cat "$REPORT"
if [[ $status -ne 0 ]]; then
  echo "Volume pointer smoke FAILED (exit $status). Log: $LOG" >&2
  grep -E 'volume-|focus target|outside-target|over=welcome|error|panicked' "$LOG" | grep -v chrome-icon | tail -n 80 >&2 || true
  exit 1
fi
echo "Volume pointer smoke passed in $OUT_DIR"
