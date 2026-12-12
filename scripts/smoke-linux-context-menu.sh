#!/usr/bin/env bash
# X11/Xvfb smoke for the player-wide context-menu routing and curated menu fit.
# It verifies that non-interactive player surfaces open one canonical menu,
# the first level fits at 1280x720 with Close Media visible, and controls and
# existing popovers retain their own secondary-click handling.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_OSC_TARGET_HELPER="$ROOT/scripts/linux-osc-target.sh"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-context-menu-smoke}"
FIXTURE="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import ffmpeg; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done
[[ -f "$FIXTURE" ]] || { echo "Missing media fixture: $FIXTURE" >&2; exit 127; }

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

xvfb_args=(-a)
if [[ -n "${OKP_XVFB_SERVER_NUM:-}" ]]; then
  xvfb_args=(-n "$OKP_XVFB_SERVER_NUM")
fi

screen="${OKP_CONTEXT_SMOKE_SCREEN:-1280x720}"
[[ "$screen" =~ ^[0-9]+x[0-9]+$ ]] || { echo "Invalid screen size: $screen" >&2; exit 2; }
if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run "${xvfb_args[@]}" --server-args="-screen 0 ${screen}x24 -nolisten tcp" \
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail
source "$OKP_OSC_TARGET_HELPER"

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"

export GDK_BACKEND=x11
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_CACHE_HOME="$OUT_DIR/cache"
export LIBGL_ALWAYS_SOFTWARE=1
export OKP_DEBUG_INTERACTIONS=1
export OKP_DEBUG_PLAYLIST_SMOKE=1
export OKP_ASSERT_COMMAND_MENU_FIT=1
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

context_count() {
  grep -c 'interaction: player-context-menu-open' "$OUT_DIR/app.log" 2>/dev/null || true
}

open_context() {
  local window_id="$1" x="$2" y="$3" capture="$4"
  local before after attempt
  before="$(context_count)"
  after="$before"
  for attempt in 1 2 3; do
    xdotool mousemove --window "$window_id" "$x" "$y" click 3
    sleep 1
    after="$(context_count)"
    [[ "$after" -gt "$before" ]] && break
  done
  [[ "$after" -eq $((before + 1)) ]] || {
    echo "context click at ${x},${y} opened $((after - before)) menus" >&2
    exit 1
  }
  import -window root "$OUT_DIR/$capture"
  xdotool key --clearmodifiers Escape
  xdotool key --clearmodifiers Escape
  sleep 1
}

activate_context_action() {
  local window_id="$1" query="$2" action="$3" capture="$4"
  local before_context before_action after_context after_action
  before_context="$(context_count)"
  before_action="$(grep -c "interaction: video-geometry=${action}" "$OUT_DIR/app.log" || true)"
  xdotool mousemove --window "$window_id" 560 330 click 3
  sleep 1
  xdotool type --clearmodifiers --delay 25 "$query"
  sleep 1
  import -window root "$OUT_DIR/$capture"
  xdotool key --clearmodifiers Return
  sleep 1
  after_context="$(context_count)"
  after_action="$(grep -c "interaction: video-geometry=${action}" "$OUT_DIR/app.log" || true)"
  [[ "$after_context" -eq $((before_context + 1)) ]] || {
    echo "geometry keyboard probe opened $((after_context - before_context)) menus" >&2
    exit 1
  }
  [[ "$after_action" -eq $((before_action + 1)) ]] || {
    echo "geometry keyboard probe did not activate ${action}" >&2
    exit 1
  }
}

capture_context_focus() {
  local window_id="$1" query="$2" capture="$3"
  local before after
  before="$(context_count)"
  xdotool mousemove --window "$window_id" 560 330 click 3
  sleep 1
  xdotool type --clearmodifiers --delay 25 "$query"
  xdotool key --clearmodifiers Down
  sleep 1
  import -window root "$OUT_DIR/$capture"
  xdotool key --clearmodifiers Escape
  xdotool key --clearmodifiers Escape
  sleep 1
  after="$(context_count)"
  [[ "$after" -eq $((before + 1)) ]] || {
    echo "geometry selected-state probe opened $((after - before)) menus" >&2
    exit 1
  }
}

timeout 80s "$BINARY" "$FIXTURE" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!
window_id=""
for _ in $(seq 1 60); do
  window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
  [[ -n "$window_id" ]] && break
  sleep 0.5
done
[[ -n "$window_id" ]] || { cat "$OUT_DIR/app.log" >&2; exit 1; }
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
# subtest.mkv has 3s of video and 30s of subtitles. Hold a real frame
# throughout the menu probes so EOF cannot send the double-click to Welcome.
deadline=$((SECONDS + 10))
until grep -Fq 'playlist-smoke: file-loaded subtest.mkv' "$OUT_DIR/app.log"; do
  (( SECONDS < deadline )) || { echo "fixture did not load" >&2; exit 1; }
  sleep 0.1
done
xdotool key --clearmodifiers space
osc_target "$OUT_DIR/app.log" play >/dev/null

# The shared first level must render all eight core actions and four submenus,
# keep Close Media top-level, and fit its allocated viewport without scrolling.
read -r root_width root_height < <(xdotool getdisplaygeometry)
screen="${root_width}x${root_height}"
open_context "$window_id" 560 330 "context-menu-fit-$screen.png"
grep -q 'player-command-home surface=ContextMenu core-actions=8 submenus=4 close-media-top-level=true' "$OUT_DIR/app.log" || {
  echo "context menu did not render the curated first level" >&2
  exit 1
}
grep -q 'player-command-menu-fit surface=ContextMenu .*scrolling=false close-media-top-level=true' "$OUT_DIR/app.log" || {
  echo "context menu did not fit without scrolling at $screen" >&2
  exit 1
}

drag_result=pass
if [[ "${OKP_CONTEXT_SMOKE_SKIP_DRAG:-0}" != 1 && "$root_height" -gt 720 ]]; then
  # The new secondary-click controller must not interfere with the existing
  # primary-button title drag. Move the window through the real WM drag path,
  # then restore the fixed origin used by the coordinate probes below.
  xwininfo -id "$window_id" >"$OUT_DIR/before-drag.xwininfo"
  before_drag_x="$(awk '/Absolute upper-left X:/ {print $4; exit}' "$OUT_DIR/before-drag.xwininfo")"
  before_drag_y="$(awk '/Absolute upper-left Y:/ {print $4; exit}' "$OUT_DIR/before-drag.xwininfo")"
  xdotool mousemove --window "$window_id" 300 20 mousedown 1 sleep 0.25 \
    mousemove_relative --sync 80 60 sleep 0.25 mouseup 1
  sleep 1
  xwininfo -id "$window_id" >"$OUT_DIR/after-drag.xwininfo"
  after_drag_x="$(awk '/Absolute upper-left X:/ {print $4; exit}' "$OUT_DIR/after-drag.xwininfo")"
  after_drag_y="$(awk '/Absolute upper-left Y:/ {print $4; exit}' "$OUT_DIR/after-drag.xwininfo")"
  [[ "$before_drag_x" != "$after_drag_x" || "$before_drag_y" != "$after_drag_y" ]] || {
    echo "primary-button title drag did not move the window" >&2
    exit 1
  }
  xdotool windowmove "$window_id" 0 0
  sleep 1

  # #329 whole-surface move: a left-drag that clears the threshold over the video
  # canvas (not the title bar) must also begin a compositor move, without
  # committing the pending play/pause single click.
  video_commits_before="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
  xwininfo -id "$window_id" >"$OUT_DIR/before-video-drag.xwininfo"
  before_video_x="$(awk '/Absolute upper-left X:/ {print $4; exit}' "$OUT_DIR/before-video-drag.xwininfo")"
  before_video_y="$(awk '/Absolute upper-left Y:/ {print $4; exit}' "$OUT_DIR/before-video-drag.xwininfo")"
  # Cross the GTK drag threshold first, then move the window under the WM's grab.
  xdotool mousemove --window "$window_id" 560 330 mousedown 1 sleep 0.25 \
    mousemove_relative --sync 25 20 sleep 0.2 mousemove_relative --sync 65 50 sleep 0.25 mouseup 1
  sleep 1
  xwininfo -id "$window_id" >"$OUT_DIR/after-video-drag.xwininfo"
  after_video_x="$(awk '/Absolute upper-left X:/ {print $4; exit}' "$OUT_DIR/after-video-drag.xwininfo")"
  after_video_y="$(awk '/Absolute upper-left Y:/ {print $4; exit}' "$OUT_DIR/after-video-drag.xwininfo")"
  [[ "$before_video_x" != "$after_video_x" || "$before_video_y" != "$after_video_y" ]] || {
    echo "primary-button video-surface drag did not move the window" >&2
    exit 1
  }
  grep -q 'interaction: player-window-move' "$OUT_DIR/app.log" || {
    echo "video-surface drag did not report a window move" >&2
    exit 1
  }
  video_commits_after="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
  [[ "$video_commits_before" == "$video_commits_after" ]] || {
    echo "video-surface drag leaked a play/pause single click" >&2
    exit 1
  }
  xdotool windowmove "$window_id" 0 0
  sleep 1
else
  drag_result=skipped-constrained-workarea
fi

# Video/canvas, title/background, and an empty OSC gap all route to the same
# canonical searchable command popover. Each click must produce exactly one
# open event.
open_context "$window_id" 560 330 video-context.png
open_context "$window_id" 300 20 title-context.png
open_context "$window_id" 650 638 chrome-gap-context.png

# The primary-button double-click policy remains independent: it cancels the
# delayed single-click commit and enters fullscreen exactly as before.
commits_before_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
xdotool mousemove --window "$window_id" 560 330 click --repeat 2 --delay 100 1
sleep 1
xwininfo -id "$window_id" >"$OUT_DIR/fullscreen.xwininfo"
fullscreen_width="$(awk '/Width:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
fullscreen_height="$(awk '/Height:/ {print $2; exit}' "$OUT_DIR/fullscreen.xwininfo")"
[[ "$fullscreen_width" == "$root_width" && "$fullscreen_height" == "$root_height" ]] || {
  echo "double-click did not enter fullscreen: ${fullscreen_width}x${fullscreen_height}" >&2
  exit 1
}
commits_after_double="$(grep -c 'video-single-click-committed' "$OUT_DIR/app.log" || true)"
[[ "$commits_before_double" == "$commits_after_double" ]] || {
  echo "double-click committed a pending single click" >&2
  exit 1
}
xdotool key --clearmodifiers Escape
sleep 1

# Moving the player against the lower-right workarea edge forces GTK to flip
# and clamp the click-anchored popover rather than placing it off-screen.
xdotool windowmove "$window_id" "$((root_width - 1120))" "$((root_height - 680))"
sleep 1
open_context "$window_id" 1090 520 workarea-edge-context.png
xdotool windowmove "$window_id" 0 0
sleep 1

# A real OSC button remains an interaction owner. Its secondary click is
# suppressed instead of leaking through to the player menu.
before_control="$(context_count)"
xdotool mousemove --window "$window_id" 550 330
for control in play timeline duration volume; do
  if [[ "$control" == timeline ]]; then
    # At the midpoint of this fixture there is only a subtitle track.
    read -r control_x control_y < <(osc_target "$OUT_DIR/app.log" timeline 0.05)
    xdotool mousemove --window "$window_id" "$control_x" "$control_y"
    deadline=$((SECONDS + 5))
    until grep -Fq 'interaction: seek-thumbnail=shown' "$OUT_DIR/app.log"; do
      (( SECONDS < deadline )) || { echo "timeline did not paint a frame" >&2; exit 1; }
      sleep 0.1
    done
  else
    read -r control_x control_y < <(osc_target "$OUT_DIR/app.log" "$control")
  fi
  xdotool mousemove --window "$window_id" "$control_x" "$control_y" click 3
  if [[ "$(context_count)" != "$before_control" ]]; then
    echo "right-click on $control at $control_x,$control_y opened the player menu" >&2
    exit 1
  fi
done
sleep 1
after_control="$(context_count)"
[[ "$before_control" == "$after_control" ]] || {
  echo "right-click on an OSC control leaked into the player menu" >&2
  exit 1
}
grep -q 'interaction: player-context-menu-suppressed' "$OUT_DIR/app.log" || {
  echo "control suppression was not observed" >&2
  exit 1
}

# The existing More popover is a separate native interaction surface. A
# secondary click inside it must not create the player context menu.
read -r more_x more_y < <(osc_target "$OUT_DIR/app.log" overflow)
xdotool mousemove --window "$window_id" "$more_x" "$more_y" click 1
sleep 1
import -window root "$OUT_DIR/more-popover.png"
grep -q 'player-command-home surface=More core-actions=8 submenus=4 close-media-top-level=true' "$OUT_DIR/app.log" || {
  echo "overflow menu did not render the curated first level" >&2
  exit 1
}
grep -q 'player-command-menu-fit surface=More .*scrolling=false close-media-top-level=true' "$OUT_DIR/app.log" || {
  echo "overflow menu did not fit without scrolling at $screen" >&2
  exit 1
}
before_popover="$(context_count)"
xdotool mousemove --window "$window_id" 1010 540 click 3
sleep 1
after_popover="$(context_count)"
[[ "$before_popover" == "$after_popover" ]] || {
  echo "right-click inside the More popover opened the player menu" >&2
  exit 1
}
xdotool key --clearmodifiers Escape
sleep 1

# Search receives initial focus, Down enters the result list, and Escape first
# clears the query then closes the canonical menu.
before_keyboard="$(context_count)"
xdotool mousemove --window "$window_id" 560 330 click 3
sleep 1
xdotool type --clearmodifiers --delay 25 'window'
xdotool key --clearmodifiers Down
sleep 1
import -window root "$OUT_DIR/keyboard-focus-context.png"
xdotool key --clearmodifiers Escape
xdotool key --clearmodifiers Escape
sleep 1
after_keyboard="$(context_count)"
[[ "$after_keyboard" -eq $((before_keyboard + 1)) ]] || {
  echo "keyboard context-menu probe did not open exactly one menu" >&2
  exit 1
}

# Search reaches geometry commands by label/keywords and Enter exercises their
# real libmpv action path without relying on brittle tab counts.
activate_context_action "$window_id" 'Zoom in' ZoomIn geometry-zoom-in-focus.png
activate_context_action "$window_id" 'Pan left' PanLeft geometry-pan-left-focus.png
activate_context_action "$window_id" Deinterlace ToggleDeinterlace geometry-deinterlace-focus.png
capture_context_focus "$window_id" Deinterlace geometry-deinterlace-selected.png

if grep -Fq 'playlist-smoke: eof-idle' "$OUT_DIR/app.log"; then
  echo "fixture ended during the playback probes" >&2
  exit 1
fi

# Repeat with no media: the welcome card's surrounding empty canvas is still a
# player surface, while its actual buttons remain protected by the same filter.
kill "$app_pid" 2>/dev/null || true
wait "$app_pid" 2>/dev/null || true
app_pid=""
mv "$OUT_DIR/app.log" "$OUT_DIR/playback-app.log"
timeout 30s "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!
empty_window_id=""
for _ in $(seq 1 60); do
  empty_window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
  [[ -n "$empty_window_id" ]] && break
  sleep 0.5
done
[[ -n "$empty_window_id" ]] || { cat "$OUT_DIR/app.log" >&2; exit 1; }
xdotool windowactivate "$empty_window_id" >/dev/null 2>&1 || true
sleep 3
open_context "$empty_window_id" 100 300 empty-canvas-context.png

playback_opens="$(grep -c 'interaction: player-context-menu-open' "$OUT_DIR/playback-app.log" || true)"
empty_opens="$(context_count)"
[[ "$playback_opens" -eq 10 && "$empty_opens" -eq 1 ]] || {
  echo "unexpected context-menu counts: playback=$playback_opens empty=$empty_opens" >&2
  exit 1
}

printf '%s\n' \
  'video_surface=pass' \
  'title_background=pass' \
  'chrome_gap=pass' \
  'workarea_edge_anchor=pass' \
  "context_menu_fit_${screen}=pass" \
  'timeline_thumbnail=pass' \
  'close_media_top_level=pass' \
  'control_isolation=pass' \
  'popover_isolation=pass' \
  'keyboard_traversal=pass' \
  'geometry_zoom=pass' \
  'geometry_pan=pass' \
  'geometry_deinterlace=pass' \
  'empty_canvas=pass' \
  "left_drag=$drag_result" \
  'double_click_fullscreen=pass' \
  "playback_menu_open_count=$playback_opens" \
  "empty_menu_open_count=$empty_opens" >"$OUT_DIR/results.txt"
SMOKE
then
  echo "Context-menu smoke failed. Session log: $OUT_DIR/session.log" >&2
  cat "$OUT_DIR/session.log" >&2
  exit 1
fi

echo "Context-menu smoke passed. Results: $OUT_DIR/results.txt"
