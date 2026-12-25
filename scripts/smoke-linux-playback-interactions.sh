#!/usr/bin/env bash
# Real-mpv interaction smoke for the canonical player canvas. It proves the
# immediate single-click commit (#1182), double-click undo/fullscreen, clickable
# total/remaining label, always-on-top action, and gesture isolation from the
# seek bar and side-panel control.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-playback-interactions-smoke}"
IDLE_OSC_ASSERT="$ROOT/scripts/assert-linux-idle-osc-absent.sh"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import magick xprop python3 ffmpeg; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/media"

# A dedicated two-minute video, alone in its folder so no subtitle or other
# sidecar is picked up. The shared subtest.mkv has only 3 s of video, so it
# ended long before the clicks below; the bright preview plane hides the
# content either way.
FIXTURE="$OUT_DIR/media/playback-interactions-120s.mkv"
"$ROOT/scripts/make-linux-long-video-fixture.sh" "$FIXTURE" 120

xvfb_args=(-a)
if [[ -n "${OKP_XVFB_SERVER_NUM:-}" ]]; then
  xvfb_args=(-n "$OKP_XVFB_SERVER_NUM")
fi

status=0
env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run "${xvfb_args[@]}" --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" "$IDLE_OSC_ASSERT" \
  "$ROOT/scripts/measure-linux-video-click.py" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE' || status=$?
set -euo pipefail

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
IDLE_OSC_ASSERT="$4"
CLICK_PROBE="$5"

export GDK_BACKEND=x11
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export LIBGL_ALWAYS_SOFTWARE=1
# A history of its own: Home lists what earlier runs played, also where the bar was.
export XDG_CONFIG_HOME="$OUT_DIR/config" XDG_STATE_HOME="$OUT_DIR/state" XDG_CACHE_HOME="$OUT_DIR/cache"
export OKP_DEBUG_INTERACTIONS=1
export OKP_PLAYBACK_FRAME_PREVIEW=bright
export OKP_FIXED_VIEWPORT_SMOKE=1
export OKP_DISABLE_MPRIS=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_SKIP_UPDATE_CHECK=1

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
wm_pid=$!
app_pid=""
cleanup() {
  [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null || true
  kill "$wm_pid" 2>/dev/null || true
}
trap cleanup EXIT
for _ in $(seq 1 600); do
  xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' && break
  sleep 0.05
done
xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' || {
  echo "xfwm4 did not become ready" >&2
  exit 75
}

# "X Y W H" of a part of the window, whole pixels, as the player last published it.
part() {
  awk -v prefix="interaction: geometry part=$1 " '
    index($0, prefix) == 1 {
      for (i = 1; i <= NF; i++) { split($i, pair, "="); value[pair[1]] = pair[2] }
      found = 1
    }
    END {
      if (!found) exit 1
      printf "%d %d %d %d\n", value["local-x"], value["local-y"], value["w"], value["h"]
    }' "$OUT_DIR/app.log" || { echo "the player published no place for $1" >&2; return 1; }
}

# "X Y" in the middle of a part.
middle() {
  local x y w h place
  place="$(part "$1")" || return 1
  read -r x y w h <<<"$place"
  echo "$((x + w / 2)) $((y + h / 2))"
}

click_part() {
  local place x y
  place="$(middle "$1")" || exit 1
  read -r x y <<<"$place"
  xdotool mousemove --window "$window_id" "$x" "$y" click 1
}

is_fullscreen() {
  xprop -id "$window_id" _NET_WM_STATE | grep -q _NET_WM_STATE_FULLSCREEN
}

timeout 90s "$BINARY" "$FIXTURE" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!
sleep 6
window_id="$(xdotool search --name 'OK Player' | head -n1)"
[[ -n "$window_id" ]] || { cat "$OUT_DIR/app.log" >&2; exit 1; }
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
sleep 1

# Use the same release-to-submit measurement as CI. The delivery time is
# reported separately. Paused playback pins the OSC beyond its idle timeout.
xdotool mousemove --window "$window_id" 560 330
sleep 0.3
timing="$(python3 -I "$CLICK_PROBE" "$OUT_DIR/app.log" "${OKP_CLICK_LATENCY_LIMIT_MS:-250}")"
read -r _ single_click_latency_ms input_ms end_to_end_ms <<<"$timing"
echo "$single_click_latency_ms" >"$OUT_DIR/single-click-latency-ms.txt"
sleep 4
import -window "$window_id" "$OUT_DIR/single-click-paused.png"
pill="$(part osc-pill-0)"
read -r pill_x pill_y pill_w pill_h <<<"$pill"
paused_bottom_max="$(magick "$OUT_DIR/single-click-paused.png" -crop "${pill_w}x${pill_h}+${pill_x}+${pill_y}" -colorspace gray -format '%[fx:maxima]' info:)"
awk -v value="$paused_bottom_max" 'BEGIN { exit !(value > 0.50) }' || {
  echo "single click did not pause/pin chrome: bottom maxima=$paused_bottom_max" >&2
  exit 1
}

# The bar numbers its slots in the order of OscControlId::CANONICAL_ORDER. A changed order
# does not go unnoticed: each click below has to do what its control does.
time_label=osc-slot-5
chapters_button=osc-slot-10

# The trailing label is a real click target and toggles remaining -> total.
click_part "$time_label"
sleep 1
grep -q 'interaction: time-label=Total' "$OUT_DIR/app.log" || {
  echo "time label click did not toggle to total" >&2
  exit 1
}

# Seek and panel actions live above the GLArea. They must not reach the video
# click handler while remaining functional targets of their own.
commits_before="$(grep -c 'video-single-click-released' "$OUT_DIR/app.log" || true)"
click_part osc-timeline-0
panel_from=$(( $(wc -l <"$OUT_DIR/app.log") + 1 ))
click_part "$chapters_button"
sleep 1
tail -n +"$panel_from" "$OUT_DIR/app.log" | grep -q '^interaction: geometry part=side-panel ' || {
  echo "the Chapters button did not open the side panel" >&2
  exit 1
}
click_part "$chapters_button"
sleep 1
commits_after="$(grep -c 'video-single-click-released' "$OUT_DIR/app.log" || true)"
[[ "$commits_before" == "$commits_after" ]] || {
  echo "seek/panel interaction leaked into video click handling" >&2
  exit 1
}

# Resume with one click, then wait for playing-idle chrome to clear. The
# assertion reads the auto-hide edge the shell traces, not pixels: under the
# software GL stack the first fade can keep the main thread compiling shaders
# for seconds, so a screenshot after a fixed delay still shows the last frame
# painted with the OSC up (#1197). After the seek and panel clicks keyboard
# focus stays in the OSC; that must not keep it pinned.
resume_from=$(( $(wc -l <"$OUT_DIR/app.log") + 1 ))
xdotool mousemove --window "$window_id" 560 330 click 1
resumed="" chrome_state=""
for _ in $(seq 1 100); do
  since_resume="$(tail -n +"$resume_from" "$OUT_DIR/app.log")"
  grep -q 'interaction: play-button paused=false' <<<"$since_resume" && resumed=1
  chrome_state="$(grep -o 'interaction: chrome revealed=[a-z]*' <<<"$since_resume" | tail -n1 || true)"
  [[ -n "$resumed" && "$chrome_state" == *revealed=false ]] && break
  sleep 0.2
done
import -window "$window_id" "$OUT_DIR/single-click-playing.png"
[[ -n "$resumed" ]] || {
  echo "second single click did not resume playback" >&2
  exit 1
}
[[ "$chrome_state" == *revealed=false ]] || {
  echo "OSC did not auto-hide within 20 s of resuming: last chrome trace '${chrome_state:-none}'" >&2
  exit 1
}

# The first click of a double-click toggles play/pause at once; the second one
# undoes it and enters fullscreen, so playback ends where it was.
commits_before_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
undos_before_double="$(grep -c 'video-double-click-undo-play-pause' "$OUT_DIR/app.log" || true)"
xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
sleep 1
xwininfo -id "$window_id" >"$OUT_DIR/fullscreen.xwininfo"
fs_width="$(awk '/Width:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
fs_height="$(awk '/Height:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
is_fullscreen && [[ "$fs_width" == 1280 && "$fs_height" == 900 ]] || {
  echo "double click did not enter fullscreen: ${fs_width}x${fs_height}" >&2
  exit 1
}
sleep 4
commits_after_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
undos_after_double="$(grep -c 'video-double-click-undo-play-pause' "$OUT_DIR/app.log" || true)"
(( commits_after_double - commits_before_double == 1 && undos_after_double - undos_before_double == 1 )) || {
  echo "double click did not undo exactly its own first-click toggle: commits=$((commits_after_double - commits_before_double)) undos=$((undos_after_double - undos_before_double))" >&2
  exit 1
}
grep -q 'interaction: video-double-click-fullscreen' "$OUT_DIR/app.log" || {
  echo "double-click intent was not observed" >&2
  exit 1
}
xdotool key --clearmodifiers Escape
sleep 1

# Repeated enter/exit cycles must alternate deterministically with no missed
# toggle — the P0 double-click regression (#330). Each double-click flips the
# window between windowed and fullscreen; the intent policy keeps a rapid toggle
# from repeating a stale request instead of reversing it.
double_click_toggles_before="$(grep -c 'video-double-click-fullscreen' "$OUT_DIR/app.log" || true)"
for cycle in 1 2 3 4; do
  xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
  sleep 1
  if (( cycle % 2 == 1 )); then
    is_fullscreen || { echo "cycle $cycle did not enter fullscreen" >&2; exit 1; }
  elif is_fullscreen; then
    echo "cycle $cycle did not leave fullscreen" >&2
    exit 1
  fi
done
double_click_toggles_after="$(grep -c 'video-double-click-fullscreen' "$OUT_DIR/app.log" || true)"
[[ "$double_click_toggles_after" -ge $((double_click_toggles_before + 4)) ]] || {
  echo "repeated double-click cycles missed a toggle: before=$double_click_toggles_before after=$double_click_toggles_after" >&2
  exit 1
}
# Restore the windowed geometry so the trailing chrome interactions run in a
# known state.
if is_fullscreen; then
  xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
  sleep 1
fi

# The canonical pin is a real EWMH above-state action on X11.
import -window "$window_id" "$OUT_DIR/always-on-top-off.png"
click_part window-pin-0
pin="$(part window-pin-0)"
read -r pin_x pin_y pin_w pin_h <<<"$pin"
pin_crop="${pin_w}x${pin_h}+${pin_x}+${pin_y}"
sleep 1
xprop -id "$window_id" _NET_WM_STATE >"$OUT_DIR/window-state.txt"
grep -q '_NET_WM_STATE_ABOVE' "$OUT_DIR/window-state.txt" || {
  echo "always-on-top action did not set _NET_WM_STATE_ABOVE" >&2
  cat "$OUT_DIR/window-state.txt" >&2
  exit 1
}
import -window "$window_id" "$OUT_DIR/always-on-top.png"
pin_delta="$(magick compare -metric RMSE \
  <(magick "$OUT_DIR/always-on-top-off.png" -crop "$pin_crop" +repage png:-) \
  <(magick "$OUT_DIR/always-on-top.png" -crop "$pin_crop" +repage png:-) \
  null: 2>&1 || true)"
pin_delta_normalized="$(sed -n 's/.*(\([^()]\+\)).*/\1/p' <<<"$pin_delta")"
if [[ -z "$pin_delta_normalized" ]] || ! awk -v value="$pin_delta_normalized" 'BEGIN { exit !(value > 0.005) }'; then
  echo "always-on-top selected state did not render distinctly: RMSE=$pin_delta" >&2
  exit 1
fi

# Close Media returns to the idle canvas. The standard OSC must be gone from
# painting, focus traversal, and hit testing; the core projection covers the
# latter two, while this real-window capture guards the actual unmap/render
# transition after the X shortcut unloads mpv.
#
# The pin keeps keyboard focus after the click above, so this also proves the
# shortcut is taken past a focused control. Each stage waits on what the shell
# records rather than a fixed delay (#1233): the key and its result, then the
# first idle layout, then a painted idle frame. Under the software GL stack the
# first idle paint can trail the layout by seconds while llvmpipe compiles
# shaders, and a capture taken earlier still shows the last playing frame.
osc_band="${pill_w}x18+${pill_x}+$((pill_y + pill_h / 2 - 9))"
close_from=$(( $(wc -l <"$OUT_DIR/app.log") + 1 ))
xdotool key --clearmodifiers x
close_trace="" idle_seq=""
for _ in $(seq 1 100); do
  since_close="$(tail -n +"$close_from" "$OUT_DIR/app.log")"
  close_trace="$(grep -o 'interaction: keyboard=close-media .*' <<<"$since_close" | tail -n1 || true)"
  idle_seq="$(sed -n 's/^interaction: geometry part=idle-headline-0 reason=[a-z]* seq=\([0-9]*\) .*/\1/p' <<<"$since_close" | head -n1)"
  [[ -n "$close_trace" && -n "$idle_seq" ]] && break
  sleep 0.2
done
[[ -n "$close_trace" ]] || {
  echo "Close Media shortcut was not handled within 20 s of the X key" >&2
  exit 1
}
[[ "$close_trace" == *" closed=true "* ]] || {
  echo "Close Media shortcut did not close the media: '$close_trace'" >&2
  exit 1
}
[[ "$close_trace" == *" focus=okp-"* ]] || {
  echo "Close Media ran without a player control focused, so the focus case is untested: '$close_trace'" >&2
  exit 1
}
[[ -n "$idle_seq" ]] || {
  echo "no idle-canvas layout within 20 s of Close Media" >&2
  exit 1
}
if grep -q "^interaction: geometry part=osc reason=[a-z]* seq=$idle_seq " <<<"$since_close"; then
  echo "Close Media idle layout $idle_seq still maps the standard OSC" >&2
  exit 1
fi
for _ in $(seq 1 40); do
  import -window "$window_id" "$OUT_DIR/close-media.png"
  if "$IDLE_OSC_ASSERT" "$OUT_DIR/close-media.png" "Close Media idle canvas" "$osc_band" >/dev/null 2>&1; then
    break
  fi
  sleep 0.5
done
# Assert on the last capture and report its residual: a frame still showing
# the OSC 20 s after the idle layout is a real leak, not a late paint.
"$IDLE_OSC_ASSERT" "$OUT_DIR/close-media.png" "Close Media idle canvas" "$osc_band"
headline="$(part idle-headline-0)"
read -r headline_x headline_y headline_w headline_h <<<"$headline"
closed_identity_max="$(magick "$OUT_DIR/close-media.png" -crop "${headline_w}x${headline_h}+${headline_x}+${headline_y}" -colorspace gray -format '%[fx:maxima]' info:)"
awk -v value="$closed_identity_max" 'BEGIN { exit !(value > 0.60) }' || {
  echo "Close Media did not restore idle-canvas content: identity maxima=$closed_identity_max" >&2
  exit 1
}

released="$(grep -c 'video-single-click-released' "$OUT_DIR/app.log" || true)"
committed="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
printf '%s\n' \
  "single_click_released=$released" \
  "single_click_latency_ms=$single_click_latency_ms" \
  "single_click_input_ms=$input_ms" \
  "single_click_end_to_end_ms=$end_to_end_ms" \
  "single_click_committed=$committed" \
  "double_click_fullscreen=pass" \
  "repeated_double_click_cycles=pass" \
  "time_label_toggle=pass" \
  "seek_panel_isolation=pass" \
  "always_on_top=pass" \
  "close_media_idle_osc=pass" \
  "close_media_focus=${close_trace##* focus=}" \
  "always_on_top_pin_delta=$pin_delta_normalized" >"$OUT_DIR/results.txt"

cat >"$OUT_DIR/results.json" <<JSON
{
  "schema_version": 1,
  "x11_ewmh_always_on_top": "pass",
  "x11_state_atom": "_NET_WM_STATE_ABOVE",
  "selected_pin_image_delta": $pin_delta_normalized,
  "unsupported_compositor_result": "operator-required",
  "unsupported_compositor_expected_ui": "Always on top is unavailable on this desktop"
}
JSON
SMOKE
if (( status != 0 )); then
  echo "Playback interaction smoke failed. Session log: $OUT_DIR/session.log" >&2
  cat "$OUT_DIR/session.log" >&2
  exit "$status"
fi

echo "Playback interaction smoke passed. Results: $OUT_DIR/results.txt"
