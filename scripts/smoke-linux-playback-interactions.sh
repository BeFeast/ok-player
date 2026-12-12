#!/usr/bin/env bash
# Real-mpv interaction smoke for the canonical player canvas. It proves the
# delayed single-click commit, double-click cancellation/fullscreen, clickable
# total/remaining label, always-on-top action, and gesture isolation from the
# seek bar and side-panel control.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_OSC_TARGET_HELPER="$ROOT/scripts/linux-osc-target.sh"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-playback-interactions-smoke}"
FIXTURE="$OUT_DIR/playback.mp4"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import magick xprop ffmpeg; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"
# The midpoint seek must leave real video playing throughout the fullscreen cycles.
ffmpeg -nostdin -loglevel error -f lavfi -i 'color=c=gray:s=640x360:r=12:d=60' \
  -c:v libx264 -preset ultrafast -g 12 -pix_fmt yuv420p -y "$FIXTURE"

xvfb_args=(-a)
if [[ -n "${OKP_XVFB_SERVER_NUM:-}" ]]; then
  xvfb_args=(-n "$OKP_XVFB_SERVER_NUM")
fi

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run "${xvfb_args[@]}" --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail
source "$OKP_OSC_TARGET_HELPER"

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export XDG_CONFIG_HOME="$OUT_DIR/config" XDG_STATE_HOME="$OUT_DIR/state" XDG_CACHE_HOME="$OUT_DIR/cache"
export OKP_DEBUG_PLAYLIST_SMOKE=1
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export LIBGL_ALWAYS_SOFTWARE=1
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
sleep 1

timeout 60s "$BINARY" "$FIXTURE" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!
deadline=$((SECONDS + 12))
until grep -Fq 'playlist-smoke: file-loaded playback.mp4' "$OUT_DIR/app.log"; do
  (( SECONDS < deadline )) || { echo "fixture did not load" >&2; exit 1; }
  sleep 0.1
done
window_id=""
while [[ -z "$window_id" ]]; do
  (( SECONDS < deadline )) || { echo "player window did not map" >&2; exit 1; }
  window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
  sleep 0.1
done
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
sleep 1

# The root controls hit testing for the whole transport. Its children remain
# mapped during auto-hide so that the CSS fade can finish. Closing unmaps it.
assert_osc_state() {
  awk -v expected="$1" '
    $2 == "geometry" && $3 == "part=window" { snapshot++; state = "unmapped" }
    $2 == "geometry" && $3 == "part=osc" { state = /interactive=1/ ? "active" : "hidden" }
    END { exit !(snapshot && state == expected) }
  ' "$OUT_DIR/app.log" || { echo "expected $1 playback controls at $2" >&2; exit 1; }
}

# A single canvas click commits after the desktop double-click interval. Paused
# playback pins the OSC, so it remains visible well past the 2.5s idle timeout.
xdotool mousemove --window "$window_id" 560 330 click 1
sleep 4
import -window "$window_id" "$OUT_DIR/single-click-paused.png"
[[ "$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log")" == 1 ]] || {
  echo "first canvas click did not commit exactly once" >&2
  exit 1
}
assert_osc_state active pause
osc_target "$OUT_DIR/app.log" play >/dev/null

# Outside the volume controls the same arrow must still seek in the player.
xdotool key --clearmodifiers Right
deadline=$((SECONDS + 3))
until grep -Fq 'interaction: keyboard=seek-forward' "$OUT_DIR/app.log"; do
  (( SECONDS < deadline )) || { echo "Right did not seek on the canvas" >&2; exit 1; }
  sleep 0.1
done

# The trailing label is a real click target and toggles remaining -> total.
read -r x y < <(osc_target "$OUT_DIR/app.log" duration)
xdotool mousemove --window "$window_id" "$x" "$y" click 1
sleep 1
grep -q 'interaction: time-label=Total' "$OUT_DIR/app.log" || {
  echo "time label click did not toggle to total" >&2
  exit 1
}

# Seek and panel actions live above the GLArea. They must not schedule a video
# click while remaining functional targets of their own.
commits_before="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
read -r x y < <(osc_target "$OUT_DIR/app.log" timeline)
xdotool mousemove --window "$window_id" "$x" "$y" click 1
read -r x y < <(osc_target "$OUT_DIR/app.log" chapters)
xdotool mousemove --window "$window_id" "$x" "$y" click 1
sleep 1
read -r x y < <(osc_target "$OUT_DIR/app.log" chapters)
xdotool mousemove --window "$window_id" "$x" "$y" click 1
sleep 1
commits_after="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
[[ "$commits_before" == "$commits_after" ]] || {
  echo "seek/panel interaction leaked into video click handling" >&2
  exit 1
}

# Resume with one click, then wait for playing-idle chrome to clear.
xdotool mousemove --window "$window_id" 560 330 click 1
sleep 4
import -window "$window_id" "$OUT_DIR/single-click-playing.png"
[[ "$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log")" == 2 ]] || {
  echo "second canvas click did not resume playback" >&2
  exit 1
}
assert_osc_state hidden "playing idle"

# Double-click must cancel its pending single-click and enter fullscreen without
# a pause flash. A playing fullscreen surface still clears its OSC after idle.
commits_before_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
sleep 1
xwininfo -id "$window_id" >"$OUT_DIR/fullscreen.xwininfo"
fs_width="$(awk '/Width:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
fs_height="$(awk '/Height:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
[[ "$fs_width" == 1280 && "$fs_height" == 900 ]] || {
  echo "double click did not enter fullscreen: ${fs_width}x${fs_height}" >&2
  exit 1
}
sleep 4
assert_osc_state hidden "fullscreen idle"
commits_after_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
[[ "$commits_before_double" == "$commits_after_double" ]] || {
  echo "double click committed the pending single click" >&2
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
  cycle_width="$(xwininfo -id "$window_id" | awk '/Width:/ {print $2; exit}')"
  if (( cycle % 2 == 1 )); then
    [[ "$cycle_width" == 1280 ]] || {
      echo "cycle $cycle did not enter fullscreen: width=$cycle_width" >&2
      exit 1
    }
  else
    [[ "$cycle_width" != 1280 ]] || {
      echo "cycle $cycle did not leave fullscreen: width=$cycle_width" >&2
      exit 1
    }
  fi
done
double_click_toggles_after="$(grep -c 'video-double-click-fullscreen' "$OUT_DIR/app.log" || true)"
[[ "$double_click_toggles_after" -ge $((double_click_toggles_before + 4)) ]] || {
  echo "repeated double-click cycles missed a toggle: before=$double_click_toggles_before after=$double_click_toggles_after" >&2
  exit 1
}
# Restore the windowed geometry so the trailing chrome interactions run in a
# known state.
if [[ "$(xwininfo -id "$window_id" | awk '/Width:/ {print $2; exit}')" == 1280 ]]; then
  xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
  sleep 1
fi

# The canonical pin is a real EWMH above-state action on X11.
xdotool mousemove --window "$window_id" 540 290
sleep 0.4
read -r pin_x pin_y pin_w pin_h < <(player_geometry "$OUT_DIR/app.log" window-pin-0)
pin_rect="${pin_w}x${pin_h}+${pin_x}+${pin_y}"
import -window "$window_id" "$OUT_DIR/always-on-top-off.png"
read -r x y < <(player_geometry "$OUT_DIR/app.log" window-pin-0 0.5)
xdotool mousemove --window "$window_id" "$x" "$y" click 1
sleep 1
xprop -id "$window_id" _NET_WM_STATE >"$OUT_DIR/window-state.txt"
grep -q '_NET_WM_STATE_ABOVE' "$OUT_DIR/window-state.txt" || {
  echo "always-on-top action did not set _NET_WM_STATE_ABOVE" >&2
  cat "$OUT_DIR/window-state.txt" >&2
  exit 1
}
xdotool mousemove --window "$window_id" 540 290
sleep 0.4
import -window "$window_id" "$OUT_DIR/always-on-top.png"
pin_delta="$(magick compare -metric RMSE \
  <(magick "$OUT_DIR/always-on-top-off.png" -crop "$pin_rect" +repage png:-) \
  <(magick "$OUT_DIR/always-on-top.png" -crop "$pin_rect" +repage png:-) \
  null: 2>&1 || true)"
pin_delta_normalized="$(sed -n 's/.*(\([^()]\+\)).*/\1/p' <<<"$pin_delta")"
if [[ -z "$pin_delta_normalized" ]] || ! awk -v value="$pin_delta_normalized" 'BEGIN { exit !(value > 0.005) }'; then
  echo "always-on-top selected state did not render distinctly: RMSE=$pin_delta" >&2
  exit 1
fi

# Closing the source must unmap the controls and restore the Welcome actions.
xdotool key --clearmodifiers x
sleep 2
import -window "$window_id" "$OUT_DIR/close-media.png"
assert_osc_state unmapped "Close Media"
player_geometry "$OUT_DIR/app.log" idle-actions-0 >/dev/null

scheduled="$(grep -c 'video-single-click-scheduled' "$OUT_DIR/app.log" || true)"
committed="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
printf '%s\n' \
  "single_click_scheduled=$scheduled" \
  "single_click_committed=$committed" \
  "double_click_fullscreen=pass" \
  "repeated_double_click_cycles=pass" \
  "canvas_right_seek=pass" \
  "time_label_toggle=pass" \
  "seek_panel_isolation=pass" \
  "always_on_top=pass" \
  "close_media_idle_osc=pass" \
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
then
  echo "Playback interaction smoke failed. Session log: $OUT_DIR/session.log" >&2
  cat "$OUT_DIR/session.log" >&2
  exit 1
fi

echo "Playback interaction smoke passed. Results: $OUT_DIR/results.txt"
