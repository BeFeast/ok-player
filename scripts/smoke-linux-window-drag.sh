#!/usr/bin/env bash
# X11/Xvfb regression for thresholded player-surface window movement.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
ISOLATED_XVFB="$ROOT/scripts/run-linux-isolated-xvfb-session.sh"
ISOLATED_DBUS="$ROOT/scripts/run-linux-isolated-dbus-session.sh"

if [[ "${1:-}" == "--inner" ]]; then
  shift
  BINARY="${1:?missing binary}"
  FIXTURE="${2:?missing fixture}"
  OUT_DIR="${3:?missing output directory}"

  export GDK_BACKEND=x11
  export GTK_USE_PORTAL=0
  export NO_AT_BRIDGE=1
  export XDG_SESSION_TYPE=x11
  export XDG_CURRENT_DESKTOP=XFCE
  export XDG_STATE_HOME="$OUT_DIR/state"
  export XDG_CONFIG_HOME="$OUT_DIR/config"
  export XDG_CACHE_HOME="$OUT_DIR/cache"
  export LIBGL_ALWAYS_SOFTWARE=1
  export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
  export OKP_DEBUG_INTERACTIONS=1
  export OKP_DEBUG_PLAYLIST_SMOKE=1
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
    if xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id'; then
      break
    fi
    sleep 0.05
  done
  xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' || {
    echo "xfwm4 did not become ready" >&2
    exit 75
  }

  window_geometry() {
    xwininfo -id "$1" | awk '
      /Absolute upper-left X:/ { x = $4 }
      /Absolute upper-left Y:/ { y = $4 }
      /Width:/ { w = $2 }
      /Height:/ { h = $2 }
      END { print x, y, w, h }
    '
  }

  # "X Y W H" of a part of the window, whole pixels, as the player last published it.
  part() {
    awk -v prefix="interaction: geometry part=$1 " '
      index($0, prefix) == 1 {
        for (i = 1; i <= NF; i++) { split($i, pair, "="); value[pair[1]] = pair[2] }
        found = 1
      }
      END { printf "%d %d %d %d\n", value["local-x"], value["local-y"], value["w"], value["h"]; exit !found }
    ' "$2" || { echo "the player published no place for $1" >&2; return 1; }
  }

  # Whether a page, and not the video, takes the pointer, by what was published from line $2 on.
  home_is_shown() {
    tail -n +"$2" "$1" | awk '
      index($0, "interaction: geometry part=welcome ") == 1 { shown = / interactive=1( |$)/ }
      END { exit !shown }
    '
  }

  # Wait until "$@" holds. A busy machine needs its time; a player that never gets there says so.
  wait_until() {
    local what="$1" log="$2"
    shift 2
    for _ in $(seq 1 1200); do
      "$@" && return 0
      kill -0 "$app_pid" 2>/dev/null || break
      sleep 0.1
    done
    echo "the player did not get to this point: $what. Its last words:" >&2
    tail -n 25 "$log" >&2
    exit 1
  }

  # The engine has the film, and no page is over it. The window exists before that.
  film_is_in_front() {
    grep -q '^playlist-smoke: file-loaded' "$1" &&
      grep -q '^interaction: geometry part=welcome ' "$1" &&
      ! home_is_shown "$1" 1
  }

  home_bar_is_published() {
    part idle-footer-0 "$1" >/dev/null 2>&1 && part idle-footer-button-0 "$1" >/dev/null 2>&1
  }

  home_buttons_are_published() {
    part idle-actions-0 "$1" >/dev/null 2>&1
  }

  # The window takes the shape of the film once it knows it. Whether that is over: the size is the
  # same for a second.
  size_has_settled() {
    local before now
    before="$(window_geometry "$1")"
    for _ in $(seq 1 10); do
      sleep 0.1
      now="$(window_geometry "$1")"
      [[ "$now" == "$before" ]] || return 1
    done
  }

  # Whether the window left the place "X Y" it had before.
  moved_from() {
    local x y
    read -r x y _ _ < <(window_geometry "$1")
    (( x - $2 > 10 || $2 - x > 10 || y - $3 > 10 || $3 - y > 10 ))
  }

  wait_for_window() {
    local id=""
    for _ in $(seq 1 480); do
      id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | head -n1 || true)"
      [[ -n "$id" ]] && break
      kill -0 "$app_pid" 2>/dev/null || break
      sleep 0.25
    done
    [[ -n "$id" ]] || return 1
    printf '%s\n' "$id"
  }

  assert_alive() {
    kill -0 "$app_pid" 2>/dev/null || {
      echo "player exited during $1" >&2
      exit 1
    }
  }

  drag_completion_count() {
    awk '/interaction: player-window-move-(end|cancel)/ { count++ } END { print count + 0 }' "$1"
  }

  latest_drag_sequence() {
    awk '
      /interaction: player-window-move-begin sequence=/ {
        for (field = 1; field <= NF; field++) {
          if ($field ~ /^sequence=[0-9]+$/) {
            split($field, pair, "=")
            sequence = pair[2]
          }
        }
      }
      END { print sequence + 0 }
    ' "$1"
  }

  drag_begin_count() {
    awk '/interaction: player-window-move-begin sequence=/ { count++ } END { print count + 0 }' "$1"
  }

  begin_drag_sequence() {
    local id="$1" x="$2" y="$3" log="$4"
    local previous_sequence current_sequence
    previous_sequence="$(latest_drag_sequence "$log")"
    xdotool mousemove --window "$id" "$x" "$y" mousedown 1
    for _ in $(seq 1 200); do
      current_sequence="$(latest_drag_sequence "$log")"
      if [[ "$current_sequence" -gt "$previous_sequence" ]]; then
        printf '%s\n' "$current_sequence"
        return 0
      fi
      sleep 0.05
    done
    xdotool mouseup 1 >/dev/null 2>&1 || true
    tail -n 25 "$log" >&2
    return 1
  }

  wait_for_drag_sequence_handoff() {
    local log="$1" expected_sequence="$2"
    for _ in $(seq 1 40); do
      if awk -v expected="$expected_sequence" \
        '$0 == "interaction: player-window-move sequence=" expected { found = 1 } END { exit !found }' \
        "$log"; then
        return 0
      fi
      sleep 0.05
    done
    return 1
  }

  now_ms() {
    local micro="${EPOCHREALTIME/[.,]/}"
    echo "$((micro / 1000))"
  }

  # Move the pressed pointer until the window has left the place "X Y". The window manager takes
  # the pointer some time after the player asked it to, so the button stays down until then: a
  # release that comes first leaves the window where it was. A busy machine is given its time, but
  # a window that follows after more than 10 s is broken for a viewer. "took" is the time in ms.
  pull_until_moved() {
    local id="$1" from_x="$2" from_y="$3" started
    started="$(now_ms)"
    for _ in $(seq 1 100); do
      xdotool mousemove_relative --sync 9 6
      sleep 0.1
      took=$(($(now_ms) - started))
      ((took <= ${OKP_MOVE_LIMIT_MS:-10000})) || return 1
      moved_from "$id" "$from_x" "$from_y" && return 0
      kill -0 "$app_pid" 2>/dev/null || return 1
    done
    return 1
  }

  # A number for the results. It is said at once, so that a check that fails later has it too.
  measured() {
    echo "$1=$2" | tee -a "$OUT_DIR/measured.txt"
  }

  # What the player said of its last drag, and where the window was and is.
  tell_drag() {
    local id="$1" from_x="$2" from_y="$3" log="$4"
    echo "the window was at $from_x $from_y, and is at $(window_geometry "$id")" >&2
    awk '/player-window-move-begin/ { said = "" } { said = said $0 "\n" } END { printf "%s", said }' \
      "$log" | tail -n 40 >&2
  }

  drag_and_assert_handoff() {
    local id="$1" x="$2" y="$3" label="$4" log="$5"
    local sequence from_x from_y
    read -r from_x from_y _ _ < <(window_geometry "$id")
    sequence="$(begin_drag_sequence "$id" "$x" "$y" "$log")" || {
      echo "$label did not begin a fresh GTK drag sequence" >&2
      exit 1
    }
    local moved=yes
    pull_until_moved "$id" "$from_x" "$from_y" || moved=no
    measured "${label//-/_}_moved_after_ms" "$took"
    xdotool mouseup 1
    sleep 0.8
    assert_alive "$label"
    wait_for_drag_sequence_handoff "$log" "$sequence" || {
      echo "$label sequence $sequence did not produce a native handoff" >&2
      tell_drag "$id" "$from_x" "$from_y" "$log"
      exit 1
    }
    if [[ "$moved" == no ]] || ! moved_from "$id" "$from_x" "$from_y"; then
      echo "$label did not move the window" >&2
      tell_drag "$id" "$from_x" "$from_y" "$log"
      exit 1
    fi
  }

  timeout 300s "$BINARY" "$FIXTURE" >"$OUT_DIR/playback-app.log" 2>&1 &
  app_pid=$!
  window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/playback-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
  wait_until "the film is in front" "$OUT_DIR/playback-app.log" \
    film_is_in_front "$OUT_DIR/playback-app.log"
  wait_until "the window keeps its size" "$OUT_DIR/playback-app.log" size_has_settled "$window_id"
  read -r _ _ window_width window_height < <(window_geometry "$window_id")
  center_x=$((window_width / 2))
  center_y=$((window_height / 2))

  drag_and_assert_handoff \
    "$window_id" "$center_x" "$center_y" video-surface-drag "$OUT_DIR/playback-app.log"
  xdotool windowmove "$window_id" 80 80
  sleep 0.5

  cancel_from=$(( $(wc -l <"$OUT_DIR/playback-app.log") + 1 ))
  # Cross the threshold, then cancel the compositor-owned move with Escape.
  read -r from_x from_y _ _ < <(window_geometry "$window_id")
  cancel_sequence="$(begin_drag_sequence \
    "$window_id" "$center_x" "$center_y" "$OUT_DIR/playback-app.log")" || {
    echo "Escape-cancelled drag did not begin a fresh GTK sequence" >&2
    exit 1
  }
  pull_until_moved "$window_id" "$from_x" "$from_y" || {
    xdotool mouseup 1
    wait_for_drag_sequence_handoff "$OUT_DIR/playback-app.log" "$cancel_sequence" ||
      echo "Escape-cancelled drag sequence $cancel_sequence did not produce a native handoff" >&2
    echo "the drag to be cancelled did not move the window" >&2
    tell_drag "$window_id" "$from_x" "$from_y" "$OUT_DIR/playback-app.log"
    exit 1
  }
  measured cancelled_drag_moved_after_ms "$took"
  # Not with --clearmodifiers: that lets the button go first, and there is no move left to cancel.
  xdotool key Escape
  xdotool mouseup 1
  sleep 0.8
  assert_alive compositor-cancel
  wait_for_drag_sequence_handoff "$OUT_DIR/playback-app.log" "$cancel_sequence" || {
    echo "Escape-cancelled drag sequence $cancel_sequence did not produce a native handoff" >&2
    exit 1
  }

  # Under xfwm4 the window manager has the keys while it moves the window: Escape puts the window
  # back where the drag began, and the player never hears it, so the film stays in front.
  if moved_from "$window_id" "$from_x" "$from_y"; then
    echo "Escape did not put the window back" >&2
    tell_drag "$window_id" "$from_x" "$from_y" "$OUT_DIR/playback-app.log"
    exit 1
  fi
  if home_is_shown "$OUT_DIR/playback-app.log" "$cancel_from"; then
    echo "Escape that cancelled a drag also took the viewer to Home" >&2
    exit 1
  fi

  # Escape with no drag under way is the player's own: from the video to Home. "Return to video" is
  # the first button of its lead, and a fresh drag must work after it. The page may still settle,
  # so its place is read again for each click.
  xdotool key Escape
  wait_until "Escape with no drag opens Home" "$OUT_DIR/playback-app.log" \
    home_is_shown "$OUT_DIR/playback-app.log" "$cancel_from"
  wait_until "Home shows its buttons" "$OUT_DIR/playback-app.log" \
    home_buttons_are_published "$OUT_DIR/playback-app.log"
  returns=0
  for _ in 1 2 3; do
    home_is_shown "$OUT_DIR/playback-app.log" "$cancel_from" || break
    read -r actions_x actions_y _ actions_h < <(part idle-actions-0 "$OUT_DIR/playback-app.log")
    returns=$((returns + 1))
    xdotool mousemove --window "$window_id" "$((actions_x + 30))" "$((actions_y + actions_h / 2))" click 1
    # A second click that comes while the first is still on its way would hit the film.
    for _ in $(seq 1 100); do
      home_is_shown "$OUT_DIR/playback-app.log" "$cancel_from" || break
      sleep 0.1
    done
    sleep 0.75
  done
  # One click is enough for a viewer. More than one is told, and is no failure of the drag.
  measured return_to_video_clicks "$returns"
  if home_is_shown "$OUT_DIR/playback-app.log" "$cancel_from"; then
    echo "Home is still shown after \"Return to video\"" >&2
    exit 1
  fi
  drag_and_assert_handoff \
    "$window_id" "$center_x" "$center_y" post-cancel-drag "$OUT_DIR/playback-app.log"
  xdotool windowmove "$window_id" 80 80
  sleep 0.5

  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
  playback_moves="$(awk '/interaction: player-window-move sequence=/ { count++ } END { print count + 0 }' "$OUT_DIR/playback-app.log")"
  [[ "$playback_moves" -ge 3 ]] || {
    echo "expected all three playback-surface move handoffs, observed $playback_moves" >&2
    exit 1
  }
  playback_begins="$(drag_begin_count "$OUT_DIR/playback-app.log")"
  [[ "$playback_begins" -ge 3 ]] || {
    echo "expected three fresh GTK drag begin boundaries, observed $playback_begins" >&2
    exit 1
  }
  playback_completions="$(drag_completion_count "$OUT_DIR/playback-app.log")"
  [[ "$playback_completions" -ge 1 ]] || {
    echo "expected at least one GTK end/cancel edge, observed $playback_completions" >&2
    exit 1
  }
  # This start is about Home, not about the queue the last one left.
  rm -f "$XDG_CONFIG_HOME/ok-player/queue-resume.json"
  timeout 300s "$BINARY" >"$OUT_DIR/idle-app.log" 2>&1 &
  app_pid=$!
  idle_window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/idle-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$idle_window_id" >/dev/null 2>&1 || true
  wait_until "Home shows its top bar" "$OUT_DIR/idle-app.log" \
    home_bar_is_published "$OUT_DIR/idle-app.log"
  wait_until "the window keeps its size" "$OUT_DIR/idle-app.log" size_has_settled "$idle_window_id"
  # Home scrolls, so its canvas does not drag the window; its top bar does. Between the page
  # tabs and the first control on the right the bar is empty.
  read -r _ bar_y _ bar_h < <(part idle-footer-0 "$OUT_DIR/idle-app.log")
  read -r control_x _ _ _ < <(part idle-footer-button-0 "$OUT_DIR/idle-app.log")
  read -r from_x from_y _ _ < <(window_geometry "$idle_window_id")
  xdotool mousemove --window "$idle_window_id" "$((control_x - 24))" "$((bar_y + bar_h / 2))" mousedown 1
  followed=yes
  pull_until_moved "$idle_window_id" "$from_x" "$from_y" || followed=no
  measured home_top_bar_moved_after_ms "$took"
  xdotool mouseup 1
  sleep 0.8
  assert_alive home-top-bar-drag
  [[ "$followed" == yes ]] && moved_from "$idle_window_id" "$from_x" "$from_y" || {
    echo "dragging the top bar of Home did not move the window" >&2
    exit 1
  }
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
  if awk '/panicked at|fatal runtime error|Aborted|core dumped/ { print FILENAME ":" FNR ":" $0; found = 1 } END { exit !found }' \
      "$OUT_DIR/playback-app.log" "$OUT_DIR/idle-app.log"; then
    echo "window-drag smoke observed a fatal process diagnostic" >&2
    exit 1
  fi

  printf '%s\n' \
    'video_surface_handoff_survival=pass' \
    'video_surface_drag_handoff=observed' \
    'compositor_cancel_survival=pass' \
    'compositor_cancel_drag_handoff=observed' \
    'compositor_cancel_window_returned=observed' \
    'compositor_cancel_kept_the_film=observed' \
    'plain_escape_opened_home=observed' \
    'post_cancel_drag=pass' \
    'post_cancel_drag_handoff=observed' \
    'fresh_drag_begin_boundaries=observed' \
    'gtk_completion_edge=observed' \
    'video_surface_window_moved=observed' \
    'home_top_bar_drag_survival=pass' \
    'home_top_bar_window_moved=observed' \
    'fatal_diagnostics=absent' >"$OUT_DIR/results.txt"
  cat "$OUT_DIR/measured.txt" >>"$OUT_DIR/results.txt"
  exit 0
fi

BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-window-drag-smoke}"
# Alone in its folder and longer than the check. subtest.mkv has 3 s of video: its folder played
# to the end during the check, and the last drag met Home instead of a film.
FIXTURE="$OUT_DIR/media/window-drag-300s.mkv"

for tool in ffmpeg xfwm4 xdotool xwininfo xprop awk timeout; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "Missing required tool: $tool" >&2
    exit 127
  }
done
[[ -x "$BINARY" ]] || { echo "Missing executable: $BINARY" >&2; exit 127; }

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"
"$ROOT/scripts/make-linux-long-video-fixture.sh" "$FIXTURE" 300

__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  "$ISOLATED_XVFB" \
  "$OUT_DIR/xvfb-evidence.txt" \
  "$OUT_DIR/xvfb.log" \
  '-screen 0 1440x900x24 -nolisten tcp' \
  "$ISOLATED_DBUS" \
  "$OUT_DIR/dbus-evidence.txt" \
  "$0" --inner "$BINARY" "$FIXTURE" "$OUT_DIR"

echo "Window-drag smoke passed. Results: $OUT_DIR/results.txt"
