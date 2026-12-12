#!/usr/bin/env bash
# Deterministic canonical volume-control captures for issue #262.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_OSC_TARGET_HELPER="$ROOT/scripts/linux-osc-target.sh"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-volume-smoke}"
FIXTURE="$OUT_DIR/volume.mp4"
read -r -a BACKGROUNDS <<<"${OKP_VOLUME_BACKGROUNDS:-light bright dark}"
INTERACTION_ONLY="${OKP_VOLUME_INTERACTION_ONLY:-0}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import magick compare jq gdbus ffmpeg; do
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
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/config/ok-player" "$OUT_DIR/state"
# The outside click resumes playback. Keep a real video track available for
# the rest of the interaction checks, including on busy virtual displays.
ffmpeg -nostdin -loglevel error -f lavfi -i 'color=c=gray:s=640x360:r=12:d=90' \
  -c:v libx264 -preset ultrafast -g 12 -pix_fmt yuv420p -y "$FIXTURE"
cat >"$OUT_DIR/config/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "volume": 78.0 },
  "updates": { "auto_check": false }
}
JSON

capture_state() {
  local background="$1" state="$2"
  local shot="$OUT_DIR/$background-$state.png"
  local log="$OUT_DIR/app-$background-$state.log"

  if ! xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp -extension GLX' \
    dbus-run-session -- bash -s -- \
      "$BINARY" "$FIXTURE" "$OUT_DIR" "$background" "$state" "$shot" \
      >"$log" 2>&1 <<'CAPTURE'
set -euo pipefail
BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
BACKGROUND="$4"
STATE="$5"
SHOT="$6"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export OKP_PLAYBACK_FRAME_PREVIEW="$BACKGROUND"
export OKP_VOLUME_PREVIEW="$STATE"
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
xdotool key --window "$window_id" --clearmodifiers space
sleep 1

geometry="$(xwininfo -id "$window_id")"
width="$(awk '/Width:/ { print $2; exit }' <<<"$geometry")"
height="$(awk '/Height:/ { print $2; exit }' <<<"$geometry")"
x="$(awk '/Absolute upper-left X:/ { print $4; exit }' <<<"$geometry")"
y="$(awk '/Absolute upper-left Y:/ { print $4; exit }' <<<"$geometry")"
if [[ "$width" != "1120" || "$height" != "680" ]]; then
  echo "unexpected geometry ${width}x${height}" >&2
  exit 1
fi
root_shot="${SHOT%.png}-root.png"
import -window root "$root_shot"
magick "$root_shot" -crop "${width}x${height}+${x}+${y}" +repage "$SHOT"
rm -f "$root_shot"
stop_process "$app_pid"
stop_process "$wm_pid"
CAPTURE
  then
    echo "Failed to capture $background-$state. Log: $log" >&2
    cat "$log" >&2
    exit 1
  fi
}

if [[ "$INTERACTION_ONLY" != "1" ]]; then
  for background in "${BACKGROUNDS[@]}"; do
    for state in rest focus zero normal unity boost muted; do
      capture_state "$background" "$state"
    done
  done
fi

run_interaction_verification() {
  local log="$OUT_DIR/app-interaction.log"

  cat >"$OUT_DIR/config/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "volume": 78.0 },
  "updates": { "auto_check": false }
}
JSON

  if ! xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
    dbus-run-session -- bash -s -- \
      "$BINARY" "$FIXTURE" "$OUT_DIR" "${BACKGROUNDS[0]}" \
      >"$log" 2>&1 <<'INTERACTION'
set -euo pipefail
source "$OKP_OSC_TARGET_HELPER"
BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
SETTINGS="$OUT_DIR/config/ok-player/settings.json"
REPORT="$OUT_DIR/interaction-results.txt"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export OKP_PLAYBACK_FRAME_PREVIEW="$4"
export OKP_DEBUG_INTERACTIONS=1
export OKP_FIXED_VIEWPORT_SMOKE=1
export OKP_SKIP_UPDATE_CHECK=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1

cleanup() {
  stop_process "${app_pid:-}"
  stop_process "${wm_pid:-}"
}
trap cleanup EXIT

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

xfwm4 --sm-client-disable >/dev/null 2>&1 &
wm_pid=$!
# Let xfwm4 take ownership of the display before GTK maps the player.
sleep 1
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
# The window is mapped before the movie and its controls are ready. In a
# busy Xvfb session sending Space at map time can leave the fixture running.
wait_for_playback() {
  local status="$1" observed
  for _ in {1..150}; do
    observed="$(gdbus call --session \
      --dest org.mpris.MediaPlayer2.okplayer \
      --object-path /org/mpris/MediaPlayer2 \
      --method org.freedesktop.DBus.Properties.Get \
      org.mpris.MediaPlayer2.Player PlaybackStatus 2>/dev/null || true)"
    if [[ "$observed" == "(<'$status'>,)" ]]; then
      return 0
    fi
    sleep 0.1
  done
  echo "Expected $status from MPRIS, got $observed" >&2
  return 1
}
wait_for_playback Playing
xdotool windowfocus "$window_id"
xdotool key --clearmodifiers space
wait_for_playback Paused
xdotool mousemove --window "$window_id" 150 100
osc_target "$OUT_DIR/app-interaction.log" volume >/dev/null

geometry="$(xwininfo -id "$window_id")"
width="$(awk '/Width:/ { print $2; exit }' <<<"$geometry")"
height="$(awk '/Height:/ { print $2; exit }' <<<"$geometry")"
x="$(awk '/Absolute upper-left X:/ { print $4; exit }' <<<"$geometry")"
y="$(awk '/Absolute upper-left Y:/ { print $4; exit }' <<<"$geometry")"
if [[ "$width" != "1120" || "$height" != "680" ]]; then
  echo "unexpected geometry ${width}x${height}" >&2
  exit 1
fi

capture_window() {
  local shot="$1" root_shot="${1%.png}-root.png"
  import -window root "$root_shot"
  magick "$root_shot" -crop "${width}x${height}+${x}+${y}" +repage "$shot"
  rm -f "$root_shot"
}

settings_volume() {
  jq -er '.playback.volume' "$SETTINGS" 2>/dev/null
}

mpris_volume() {
  local ratio
  ratio="$(gdbus call --session \
    --dest org.mpris.MediaPlayer2.okplayer \
    --object-path /org/mpris/MediaPlayer2 \
    --method org.freedesktop.DBus.Properties.Get \
    org.mpris.MediaPlayer2.Player Volume 2>/dev/null \
    | sed -E 's/.*<([-+0-9.eE]+)>.*/\1/')"
  awk -v ratio="$ratio" 'BEGIN { printf "%.3f", ratio * 100.0 }'
}

wait_for_volume() {
  local expected="$1" label="$2" settings="" observed=""
  for _ in {1..50}; do
    settings="$(settings_volume || true)"
    observed="$(mpris_volume || true)"
    if awk -v expected="$expected" -v settings="$settings" -v observed="$observed" \
      'BEGIN { exit !(settings != "" && observed != "" &&
        (settings - expected) < 0.051 && (expected - settings) < 0.051 &&
        (observed - expected) < 0.051 && (expected - observed) < 0.051) }'; then
      printf '%s: settings=%.3f observed-mpv=%.3f\n' \
        "$label" "$settings" "$observed" >>"$REPORT"
      return 0
    fi
    sleep 0.1
  done
  echo "$label did not settle at $expected (settings=$settings observed-mpv=$observed)" >&2
  return 1
}

wait_for_settled_range() {
  local settings="" observed=""
  for _ in {1..50}; do
    settings="$(settings_volume || true)"
    observed="$(mpris_volume || true)"
    if awk -v settings="$settings" -v observed="$observed" \
      'BEGIN { exit !(settings > 120.0 && settings < 129.5 &&
        (settings - observed) < 0.051 && (observed - settings) < 0.051) }'; then
      printf '%s\n' "$settings"
      return 0
    fi
    sleep 0.1
  done
  echo "pointer-selected level did not settle (settings=$settings observed-mpv=$observed)" >&2
  return 1
}

move_to_control() {
  local x y
  read -r x y < <(osc_target "$OUT_DIR/app-interaction.log" "$@")
  xdotool mousemove --window "$window_id" "$x" "$y"
}

check_volume_geometry() {
  local log="$OUT_DIR/app-interaction.log" previous="" current
  # Do not sample a pair of identical frames at the start of the transition.
  sleep 0.4
  for _ in {1..20}; do
    current="$(player_geometry "$log" osc-timeline-0 &&
               player_geometry "$log" osc-volume-slider-0 &&
               player_geometry "$log" osc-volume-readout-0)" || return 1
    if [[ "$current" == "$previous" ]]; then
      # Use the interactive bounds after the volume animation. Both controls
      # must be reachable in the window without covering the seek target.
      awk -v width="$width" '
        NR == 1 { top = $2 }
        NR > 1 && ($1 < 0 || $2 < 0 || $1 + $3 > width || $2 + $4 > top) { invalid = 1 }
        NR == 2 { slider_right = $1 + $3; slider_bottom = $2 + $4 }
        NR == 3 { if ($1 < slider_right) invalid = 1; readout_bottom = $2 + $4 }
        END {
          if (NR != 3 || invalid) exit 1
          printf "volume-geometry: slider-bottom=%d readout-bottom=%d timeline-top=%d\n", slider_bottom, readout_bottom, top
        }
      ' <<<"$current" >>"$REPORT" || {
        printf 'Unreachable or overlapping timeline, slider and readout (x y w h):\n%s\n' "$current" >&2
        return 1
      }
      return 0
    fi
    previous="$current"
    sleep 0.15
  done
  echo "volume capsule did not settle" >&2
  return 1
}

click_volume_control() {
  # Cross the slider before selecting its high end or the exact readout.
  move_to_control volume-slider 0.5
  sleep 0.04
  move_to_control volume-slider 0.75
  sleep 0.04
  move_to_control "$@"
  sleep 0.05
  xdotool mousedown 1 sleep 0.08 mouseup 1
}

edit_volume() {
  local value="$1" focus_count
  focus_count="$(grep -c 'interaction: volume-exact-focus=entry' "$OUT_DIR/app-interaction.log" || true)"
  click_volume_control volume-readout
  for _ in {1..40}; do
    if [[ "$(grep -c 'interaction: volume-exact-focus=entry' "$OUT_DIR/app-interaction.log" || true)" -gt "$focus_count" ]]; then
      xdotool key --clearmodifiers ctrl+a
      xdotool type --clearmodifiers --delay 40 "$value"
      return 0
    fi
    sleep 0.15
  done
  echo "volume entry did not receive focus for $value" >&2
  return 1
}

: >"$REPORT"
wait_for_volume 78.0 initial

xdotool mousemove --sync --window "$window_id" 100 100
capture_window "$OUT_DIR/interaction-rest.png"
move_to_control volume
check_volume_geometry
# Hold the capsule open over the slider, clear of the speaker tooltip.
move_to_control volume-slider 0.5
sleep 0.15
capture_window "$OUT_DIR/interaction-open.png"

# Ctrl-click on the volume affordance must reset to audible unity instead of
# activating the underlying speaker/track action (Windows parity contract).
move_to_control volume
xdotool keydown Control_L
xdotool click 1
xdotool keyup Control_L
wait_for_volume 100.0 ctrl-click-unity-reset

# Five rapid pointer-wheel events complete inside one 200ms poll interval. The
# final 105% assertion proves stale observations cannot reset the nudge base.
xdotool click --repeat 5 --delay 20 4
wait_for_volume 105.0 rapid-pointer-wheel

xdotool keydown Shift_L
xdotool click 4
xdotool keyup Shift_L
wait_for_volume 105.1 shift-fine-wheel

# Enter exact-value editing through the real readout, replace the selected text with
# a changed decimal, and press Return. This proves keyboard events reach GtkEntry's
# internal editable child and activation persists through mpv/MPRIS.
edit_volume 54.7
xdotool key --clearmodifiers Return
wait_for_volume 54.7 exact-input-return-commit

# Reopen the editor, type a different decimal, and click Play directly. The changed
# value must commit on blur without reclaiming focus; Play retains the click target
# and the capsule completes its timed collapse.
move_to_control volume
sleep 0.4
edit_volume 88.4
move_to_control play
xdotool click 1
wait_for_volume 88.4 exact-input-blur-commit
wait_for_playback Playing
# Wait for the actual blur, focus transfer and collapse before the next hover.
collapsed=0
for _ in {1..80}; do
  if awk '
    /volume-exact-commit=blur/ { blurred = NR }
    /outside-target=play-focused/ { play = NR }
    /volume-capsule=closed/ && blurred && play > blurred { closed = 1 }
    END { exit !closed }
  ' "$OUT_DIR/app-interaction.log"; then
    collapsed=1
    break
  fi
  sleep 0.05
done
if [[ "$collapsed" != "1" ]]; then
  echo "Volume capsule did not collapse after focus moved to Play" >&2
  exit 1
fi

# Pointer selection establishes a high real value before wheel and keyboard clamp checks.
xdotool mousemove --window "$window_id" 100 100
sleep 0.2
move_to_control volume
check_volume_geometry
# Leave enough margin for integer pointer coordinates below the 130% clamp.
click_volume_control volume-slider 0.96
upper_selected="$(wait_for_settled_range)"
move_to_control volume
if ! awk -v level="$upper_selected" 'BEGIN { exit !(level > 120.0) }'; then
  echo "pointer high selection was unexpectedly low: $upper_selected" >&2
  exit 1
fi
printf 'pointer-high-selection: settings=%.3f observed-mpv=%.3f\n' \
  "$upper_selected" "$(mpris_volume)" >>"$REPORT"

# Tab until GTK reports the speaker has focus. Right on unrelated controls
# seeks forward and can end playback before focus reaches the speaker.
arrow_expected="$(awk -v base="$upper_selected" 'BEGIN { printf "%.3f", base + 1.0 }')"
focused_tab=""
for tab_index in {1..24}; do
  xdotool key --clearmodifiers Tab
  sleep 0.15
  if awk '/interaction: focus target=/ { target = $3 }
          END { exit target != "target=okp-volume-button" }' "$OUT_DIR/app-interaction.log"; then
    focused_tab="$tab_index"
    break
  fi
done
if [[ -z "$focused_tab" ]]; then
  echo "Tab traversal did not reach the volume arrow-key handler" >&2
  exit 1
fi
xdotool key --clearmodifiers Right
wait_for_volume "$arrow_expected" keyboard-arrow-step
printf 'keyboard-focus-traversal: tabs=%s\n' "$focused_tab" >>"$REPORT"

# The button is still focused after traversal. Wheel input was already proven by
# the 100 -> 105 exercise above; use the independent focused-keyboard path here
# to verify that the shared volume model clamps at the upper bound.
xdotool key --clearmodifiers --repeat 20 --delay 80 Right
wait_for_volume 130.0 keyboard-upper-clamp

# The focused volume button uses the same 1% arrow step and shared clamp.
xdotool key --clearmodifiers --repeat 140 --delay 5 Left
wait_for_volume 0.0 keyboard-lower-clamp
xdotool key --clearmodifiers --repeat 3 --delay 20 Left
wait_for_volume 0.0 keyboard-repeat-lower-clamp

move_to_control volume
sleep 0.5
xdotool keydown Shift_L
xdotool click 4
xdotool keyup Shift_L
wait_for_volume 0.1 focused-shift-fine-wheel

# The real M shortcut must mute and restore the last nonzero projected level.
restore_level="$(settings_volume)"
xdotool key --clearmodifiers m
wait_for_volume 0.0 keyboard-mute
xdotool key --clearmodifiers m
wait_for_volume "$restore_level" keyboard-mute-restore
INTERACTION
  then
    echo "Failed real volume interaction verification. Log: $log" >&2
    cat "$log" >&2
    exit 1
  fi

  if ! awk '
    /interaction: volume-reset=100/ { reset = NR }
    /interaction: volume-exact-focus=entry/ {
      focus_count += 1
      if (focus_count == 1) first_focus = NR
      if (focus_count == 2) second_focus = NR
    }
    /interaction: volume-exact-commit=activate/ { activate = NR }
    /interaction: volume-exact-commit=blur/ { blur = NR }
    /interaction: outside-target=play-focused/ { target = NR }
    /interaction: volume-capsule=closed/ {
      if (reset && first_focus > reset && activate > first_focus && second_focus > activate &&
          blur > second_focus && target > blur && NR > target) passed = 1
    }
    END { exit !passed }
  ' "$log"; then
    echo "Exact-volume Return/blur routing or outside-target collapse ordering failed" >&2
    cat "$log" >&2
    exit 1
  fi
  printf 'exact-input-return: decimal persisted through activation\n' \
    >>"$OUT_DIR/interaction-results.txt"
  printf 'exact-input-blur-collapse: changed decimal persisted, outside target focused, capsule closed\n' \
    >>"$OUT_DIR/interaction-results.txt"

  magick "$OUT_DIR/interaction-rest.png" -crop 382x49+706+613 "$OUT_DIR/interaction-rest-row.png"
  magick "$OUT_DIR/interaction-open.png" -crop 382x49+706+613 "$OUT_DIR/interaction-open-row.png"
  set +e
  local row_diff
  row_diff="$(compare -metric AE "$OUT_DIR/interaction-rest-row.png" "$OUT_DIR/interaction-open-row.png" null: 2>&1)"
  local compare_status=$?
  set -e
  if [[ $compare_status -gt 1 ]] || ! awk -v diff="$row_diff" 'BEGIN { exit !(diff + 0 < 5) }'; then
    echo "real hover opening reflowed the OSC row: diff=$row_diff" >&2
    exit 1
  fi
  printf 'actual-hover-row-reflow: changed-pixels=%s\n' "${row_diff%% *}" >>"$OUT_DIR/interaction-results.txt"
}

run_interaction_verification

color_fraction() {
  local image="$1" color="$2"
  magick "$image" -crop 1088x150+16+510 -alpha off -fuzz 8% \
    -transparent "$color" -alpha extract -negate -format '%[fx:mean]' info:
}

# The volume chrome sits on dark playback surfaces and takes the dark scheme's colours.
palette_color() {
  python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["dark"][sys.argv[2]])' \
    "$ROOT/brand/palette.json" "$1"
}

if [[ "$INTERACTION_ONLY" != "1" ]]; then
  level_color="$(palette_color accent)"
  boost_color="$(palette_color warning)"
  for background in "${BACKGROUNDS[@]}"; do
    level="$(color_fraction "$OUT_DIR/$background-normal.png" "$level_color")"
    amber_boost="$(color_fraction "$OUT_DIR/$background-boost.png" "$boost_color")"
    amber_muted="$(color_fraction "$OUT_DIR/$background-muted.png" "$boost_color")"
    if ! awk -v level="$level" -v boost="$amber_boost" -v muted="$amber_muted" \
      'BEGIN { exit !(level > 0.000005 && boost > 0.000005 && muted > 0.000005) }'; then
      echo "$background: canonical volume colors missing: level=$level boost=$amber_boost muted=$amber_muted" >&2
      exit 1
    fi

    set +e
    total_diff="$(compare -metric AE "$OUT_DIR/$background-rest.png" "$OUT_DIR/$background-focus.png" null: 2>&1)"
    compare_status=$?
    set -e
    if [[ $compare_status -gt 1 ]] || ! awk -v diff="$total_diff" 'BEGIN { exit !(diff + 0 > 500) }'; then
      echo "$background: focus capsule did not produce a visible floating surface: diff=$total_diff" >&2
      exit 1
    fi

    # The command group at the trailing edge must remain fixed when the volume
    # capsule opens. Exclude the independent seek row, which can pause a frame apart.
    magick "$OUT_DIR/$background-rest.png" -crop 382x49+706+613 "$OUT_DIR/$background-rest-row.png"
    magick "$OUT_DIR/$background-focus.png" -crop 382x49+706+613 "$OUT_DIR/$background-focus-row.png"
    set +e
    row_diff="$(compare -metric AE "$OUT_DIR/$background-rest-row.png" "$OUT_DIR/$background-focus-row.png" null: 2>&1)"
    compare_status=$?
    set -e
    if [[ $compare_status -gt 1 ]] || ! awk -v diff="$row_diff" 'BEGIN { exit !(diff + 0 < 5) }'; then
      echo "$background: opening volume reflowed the OSC row: diff=$row_diff" >&2
      exit 1
    fi
  done
fi

if [[ "$INTERACTION_ONLY" == "1" ]]; then
  echo "Volume interaction smoke passed in $OUT_DIR"
else
  echo "Volume smoke passed. Captured $((${#BACKGROUNDS[@]} * 7)) states and verified real GTK interactions in $OUT_DIR"
fi
