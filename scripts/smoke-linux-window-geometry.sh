#!/usr/bin/env bash
# X11/Xvfb regression for the interaction geometry diagnostic (#690).
#
# The real player is launched with OKP_DEBUG_INTERACTIONS=1, and the geometry record it
# publishes is checked against the window the display server actually has: the reported
# client size must match xwininfo, the drag target must sit inside the video plane and
# clear of every interactive chrome plane, and a press aimed from the record alone must
# reach the video surface on the first attempt. A second run with the variable unset must
# publish nothing at all.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
ISOLATED_XVFB="$ROOT/scripts/run-linux-isolated-xvfb-session.sh"
ISOLATED_DBUS="$ROOT/scripts/run-linux-isolated-dbus-session.sh"

# Sequence number of the newest published geometry snapshot.
newest_seq() {
  awk '
    index($0, "interaction: geometry part=window ") == 1 {
      for (i = 1; i <= NF; i++) { split($i, pair, "="); if (pair[1] == "seq") { seq = pair[2] } }
    }
    END { print seq }
  ' "$1"
}

# Newest value of one key on one part of the geometry record, rounded to whole pixels.
# When a sequence number is passed as $4, only that snapshot is read, so stale planes
# from earlier startup transitions cannot leak into a later check.
field() {
  awk -v part="$1" -v key="$2" -v want="${4:-}" '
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
  ' "$3"
}

# Compact mode is entered after the window maps: the app toggles it once media loads and
# then refits the window, so the first snapshots that show the compact controls can be
# taken mid-transition, with the drag target still computed from the old layout (#858).
# A verdict requires a settled snapshot with an interactive Play plane and a window size
# that matches the server (when a window id is given). Auto-hide keeps the button mapped
# for its fade, but turns off hit testing. Its rectangle can then cover the video drag
# target legitimately, even in a snapshot that stays unchanged.
# Prints the settled seq; returns 1 when no interactive Play plane was published and 2
# when a candidate was seen but the geometry never settled.
COMPACT_SETTLE_POLLS="${COMPACT_SETTLE_POLLS:-10}"
COMPACT_POLL_INTERVAL="${COMPACT_POLL_INTERVAL:-0.1}"
COMPACT_DEADLINE_POLLS="${COMPACT_DEADLINE_POLLS:-300}"

wait_for_settled_compact() {
  local log="$1" window_id="${2:-}"
  local seq last_seq="" stable=0 seen=0 candidate
  local play_w play_h play_interactive record_w record_h server_w server_h poll
  for poll in $(seq 1 "$COMPACT_DEADLINE_POLLS"); do
    # Real pointer travel keeps the controls interactive (#1565).
    if [[ -n "$window_id" ]]; then
      xdotool mousemove --window "$window_id" "$((40 + poll % 2 * 3))" 40 >/dev/null 2>&1 || true
    fi
    seq="$(newest_seq "$log")"
    candidate=0
    if [[ -n "$seq" ]]; then
      play_w="$(field compact-play w "$log" "$seq")"
      play_h="$(field compact-play h "$log" "$seq")"
      play_interactive="$(field compact-play interactive "$log" "$seq")"
      if [[ "$play_interactive" == 1 && -n "$play_w" && "$play_w" -gt 0 && -n "$play_h" && "$play_h" -gt 0 ]]; then
        seen=1
        candidate=1
        if [[ -n "$window_id" ]]; then
          record_w="$(field window w "$log" "$seq")"
          record_h="$(field window h "$log" "$seq")"
          read -r server_w server_h < <(xwininfo -id "$window_id" 2>/dev/null | awk '
            /^  Width:/ { w = $2 }
            /^  Height:/ { h = $2 }
            END { print w, h }
          ')
          [[ "$record_w" == "$server_w" && "$record_h" == "$server_h" ]] || candidate=0
        fi
      fi
    fi
    if (( candidate == 1 )); then
      if [[ "$seq" == "$last_seq" ]]; then
        stable=$((stable + 1))
      else
        stable=0
        last_seq="$seq"
      fi
      if (( stable >= COMPACT_SETTLE_POLLS )); then
        printf '%s\n' "$seq"
        return 0
      fi
    else
      stable=0
      last_seq=""
    fi
    sleep "$COMPACT_POLL_INTERVAL"
  done
  (( seen == 1 )) && return 2
  return 1
}

# Overlap verdict for one compact snapshot. Prints the planes it read as key=value
# lines; returns 1 when the drag target overlaps the compact play control.
compact_overlap_verdict() {
  local log="$1" seq="$2"
  local px py pw ph dx dy dw dh
  px="$(field compact-play local-x "$log" "$seq")"
  py="$(field compact-play local-y "$log" "$seq")"
  pw="$(field compact-play w "$log" "$seq")"
  ph="$(field compact-play h "$log" "$seq")"
  dx="$(field drag-target local-x "$log" "$seq")"
  dy="$(field drag-target local-y "$log" "$seq")"
  dw="$(field drag-target w "$log" "$seq")"
  dh="$(field drag-target h "$log" "$seq")"
  printf '%s\n' \
    "compact_seq=${seq}" \
    "compact_play_plane=${pw}x${ph}+${px},${py}" \
    "compact_drag_target=${dw}x${dh}+${dx},${dy}"
  if [[ -n "$dw" && "$dw" -gt 0 && -n "$dh" && "$dh" -gt 0 ]] \
      && (( dx < px + pw && px < dx + dw && dy < py + ph && py < dy + dh )); then
    return 1
  fi
  return 0
}

# Settle-then-verdict on an existing log, without a display. The negative controls in
# scripts/tests/window-geometry-compact-settle.Tests.sh drive this with synthetic logs.
if [[ "${1:-}" == "--compact-verdict" ]]; then
  log="${2:?missing log}"
  if compact_seq="$(wait_for_settled_compact "$log")"; then
    :
  else
    status=$?
    if (( status == 2 )); then
      echo "the compact geometry record never settled" >&2
    else
      echo "no compact geometry record with interactive Play was published" >&2
    fi
    exit 1
  fi
  compact_overlap_verdict "$log" "$compact_seq" || {
    echo "the compact drag target overlaps the compact play control" >&2
    exit 1
  }
  exit 0
fi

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

  wait_for_marker() {
    local log="$1" marker="$2"
    for _ in $(seq 1 480); do
      grep -qF "$marker" "$log" 2>/dev/null && return 0
      sleep 0.25
    done
    return 1
  }

  # Wait for one plane to appear in the newest published snapshot (and optionally for
  # another plane, such as welcome, to be non-interactive in that same snapshot).
  wait_for_plane() {
    local log="$1" part="$2" inactive="${3:-}"
    local seq w other_interactive
    for _ in $(seq 1 1200); do
      seq="$(newest_seq "$log")"
      if [[ -n "$seq" ]]; then
        w="$(field "$part" w "$log" "$seq")"
        if [[ -n "$w" && "$w" -gt 0 ]]; then
          if [[ -z "$inactive" ]]; then
            return 0
          fi
          other_interactive="$(field "$inactive" interactive "$log" "$seq")"
          if [[ -z "$other_interactive" || "$other_interactive" == "0" ]]; then
            return 0
          fi
        fi
      fi
      sleep 0.1
    done
    return 1
  }

  timeout 300s env OKP_DEBUG_INTERACTIONS=1 OKP_DEBUG_IDLE_RETURN_SMOKE=1 \
    "$BINARY" "$FIXTURE" >"$OUT_DIR/app.log" 2>&1 &
  app_pid=$!
  window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }
  xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
  wait_for_marker "$OUT_DIR/app.log" 'idle-return-smoke: file-loaded' || {
    echo "the media fixture never loaded for the geometry smoke" >&2
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }
  wait_for_plane "$OUT_DIR/app.log" drag-target welcome || {
    echo "no playback drag-target record was published without welcome covering it" >&2
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }

  size_matched=0
  for _ in $(seq 1 100); do
    seq="$(newest_seq "$OUT_DIR/app.log")"
    read -r actual_width actual_height < <(xwininfo -id "$window_id" | awk '
      /^  Width:/ { w = $2 }
      /^  Height:/ { h = $2 }
      END { print w, h }
    ')
    reported_width="$(field window w "$OUT_DIR/app.log" "$seq")"
    reported_height="$(field window h "$OUT_DIR/app.log" "$seq")"
    welcome_interactive="$(field welcome interactive "$OUT_DIR/app.log" "$seq")"
    if [[ "$reported_width" == "$actual_width" && "$reported_height" == "$actual_height" \
          && -n "$(field drag-target w "$OUT_DIR/app.log" "$seq")" \
          && ( -z "$welcome_interactive" || "$welcome_interactive" == "0" ) ]]; then
      size_matched=1
      break
    fi
    sleep 0.1
  done
  (( size_matched == 1 )) || {
    echo "reported client size ${reported_width}x${reported_height} does not match the server's ${actual_width}x${actual_height} (or welcome still active)" >&2
    tail -n 40 "$OUT_DIR/app.log" >&2
    exit 1
  }

  video_x="$(field video local-x "$OUT_DIR/app.log" "$seq")"
  video_y="$(field video local-y "$OUT_DIR/app.log" "$seq")"
  video_w="$(field video w "$OUT_DIR/app.log" "$seq")"
  video_h="$(field video h "$OUT_DIR/app.log" "$seq")"
  drag_x="$(field drag-target local-x "$OUT_DIR/app.log" "$seq")"
  drag_y="$(field drag-target local-y "$OUT_DIR/app.log" "$seq")"
  drag_w="$(field drag-target w "$OUT_DIR/app.log" "$seq")"
  drag_h="$(field drag-target h "$OUT_DIR/app.log" "$seq")"
  for value in "$video_w" "$video_h" "$drag_w" "$drag_h"; do
    [[ -n "$value" && "$value" -gt 0 ]] || {
      echo "the geometry record is missing a plane rectangle" >&2
      exit 1
    }
  done
  (( drag_x >= video_x && drag_y >= video_y )) || {
    echo "the drag target starts outside the video plane" >&2
    exit 1
  }
  (( drag_x + drag_w <= video_x + video_w && drag_y + drag_h <= video_y + video_h )) || {
    echo "the drag target extends past the video plane" >&2
    exit 1
  }

  center_x=$((drag_x + drag_w / 2))
  center_y=$((drag_y + drag_h / 2))

  # The titlebar is an interactive chrome plane over the video: the drag target must
  # already exclude it, so the aim point must miss it.
  titlebar_h="$(field titlebar h "$OUT_DIR/app.log" "$seq")"
  titlebar_interactive="$(field titlebar interactive "$OUT_DIR/app.log" "$seq")"
  if [[ -n "$titlebar_h" && "$titlebar_interactive" == "1" ]]; then
    (( center_y >= titlebar_h )) || {
      echo "the aim point lands on the titlebar chrome (${center_y} < ${titlebar_h})" >&2
      exit 1
    }
  fi

  clicks_before="$(grep -c 'interaction: video-single-click-released' "$OUT_DIR/app.log" || true)"
  xdotool mousemove --window "$window_id" "$center_x" "$center_y" click 1
  landed=0
  for _ in $(seq 1 100); do
    clicks_now="$(grep -c 'interaction: video-single-click-released' "$OUT_DIR/app.log" || true)"
    if (( clicks_now > clicks_before )); then
      landed=1
      break
    fi
    sleep 0.1
  done
  (( landed == 1 )) || {
    echo "a press aimed at the reported drag target never reached the video surface" >&2
    tail -n 40 "$OUT_DIR/app.log" >&2
    exit 1
  }

  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  # Audio lyrics put a full-window targetable surface over the video; it must be reported
  # or a drag target would be published under a lyric row.
  timeout 300s env OKP_DEBUG_INTERACTIONS=1 OKP_OPEN_LYRICS_ON_STARTUP=synced \
    "$BINARY" "$FIXTURE" >"$OUT_DIR/lyrics-app.log" 2>&1 &
  app_pid=$!
  lyrics_window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/lyrics-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$lyrics_window_id" >/dev/null 2>&1 || true
  xdotool mousemove --window "$lyrics_window_id" 60 200 >/dev/null 2>&1 || true
  wait_for_plane "$OUT_DIR/lyrics-app.log" lyrics || {
    echo "no lyrics geometry record was published" >&2
    cat "$OUT_DIR/lyrics-app.log" >&2
    exit 1
  }
  lyrics_seq="$(newest_seq "$OUT_DIR/lyrics-app.log")"
  lyrics_x="$(field lyrics local-x "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  lyrics_y="$(field lyrics local-y "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  lyrics_w="$(field lyrics w "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  lyrics_h="$(field lyrics h "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  lyrics_interactive="$(field lyrics interactive "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  [[ -n "$lyrics_w" && "$lyrics_w" -gt 0 && "$lyrics_interactive" == "1" ]] || {
    echo "the lyrics surface was not reported as an interactive plane" >&2
    exit 1
  }
  lyrics_drag_w="$(field drag-target w "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
  if [[ -n "$lyrics_drag_w" && "$lyrics_drag_w" -gt 0 ]]; then
    lyrics_drag_x="$(field drag-target local-x "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
    lyrics_drag_y="$(field drag-target local-y "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
    lyrics_drag_h="$(field drag-target h "$OUT_DIR/lyrics-app.log" "$lyrics_seq")"
    if (( lyrics_drag_x < lyrics_x + lyrics_w && lyrics_x < lyrics_drag_x + lyrics_drag_w \
          && lyrics_drag_y < lyrics_y + lyrics_h && lyrics_y < lyrics_drag_y + lyrics_drag_h )); then
      echo "a drag target was published under the lyrics surface" >&2
      exit 1
    fi
  fi
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  # With no media the welcome canvas owns the whole window and takes input, so it must be
  # reported: a drag target published underneath it would be unpressable.
  # This start is about Home, not about the queue the last one left.
  rm -f "$XDG_CONFIG_HOME/ok-player/queue-resume.json"
  timeout 300s env OKP_DEBUG_INTERACTIONS=1 "$BINARY" >"$OUT_DIR/idle-app.log" 2>&1 &
  app_pid=$!
  idle_window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/idle-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$idle_window_id" >/dev/null 2>&1 || true
  xdotool mousemove --window "$idle_window_id" 60 200 >/dev/null 2>&1 || true
  wait_for_plane "$OUT_DIR/idle-app.log" welcome || {
    echo "no idle geometry record was published" >&2
    cat "$OUT_DIR/idle-app.log" >&2
    exit 1
  }
  idle_seq="$(newest_seq "$OUT_DIR/idle-app.log")"
  welcome_x="$(field welcome local-x "$OUT_DIR/idle-app.log" "$idle_seq")"
  welcome_y="$(field welcome local-y "$OUT_DIR/idle-app.log" "$idle_seq")"
  welcome_w="$(field welcome w "$OUT_DIR/idle-app.log" "$idle_seq")"
  welcome_h="$(field welcome h "$OUT_DIR/idle-app.log" "$idle_seq")"
  welcome_interactive="$(field welcome interactive "$OUT_DIR/idle-app.log" "$idle_seq")"
  [[ -n "$welcome_w" && "$welcome_w" -gt 0 && "$welcome_interactive" == "1" ]] || {
    echo "the welcome surface was not reported as an interactive plane" >&2
    exit 1
  }
  # When idle, either a separate titlebar sits above the welcome canvas or the browse top
  # bar lives inside welcome (with the video titlebar hidden). The plane that owns a point
  # in the top strip must match whichever plane GTK actually delivers the press to.
  titlebar_center_x=$((actual_width / 2))
  idle_titlebar_h="$(field titlebar h "$OUT_DIR/idle-app.log" "$idle_seq")"
  if [[ -n "$idle_titlebar_h" && "$idle_titlebar_h" -gt 0 ]]; then
    expected_top_owner="titlebar"
    titlebar_center_y=$((idle_titlebar_h / 2))
  else
    idle_topbar_h="$(field idle-footer-0 h "$OUT_DIR/idle-app.log" "$idle_seq")"
    [[ -n "$idle_topbar_h" && "$idle_topbar_h" -gt 0 ]] || {
      echo "neither the video titlebar nor the browse top bar published a height while idle" >&2
      cat "$OUT_DIR/idle-app.log" >&2
      exit 1
    }
    expected_top_owner="idle-footer-0"
    titlebar_center_y=$((idle_topbar_h / 2))
  fi
  titlebar_owner=""
  for attempt in $(seq 1 100); do
    xdotool mousemove --window "$idle_window_id" "$((titlebar_center_x + (attempt % 2)))" "$titlebar_center_y"
    titlebar_owner="$(awk '
      index($0, "interaction: geometry part=pointer ") == 1 {
        for (i = 1; i <= NF; i++) {
          split($i, pair, "=")
          if (pair[1] == "over") { value = pair[2] }
        }
      }
      END { print value }
    ' "$OUT_DIR/idle-app.log")"
    [[ "$titlebar_owner" == "$expected_top_owner" ]] && break
    sleep 0.2
  done
  [[ "$titlebar_owner" == "$expected_top_owner" ]] || {
    echo "a point on the top strip was reported as owned by ${titlebar_owner:-nothing} (expected ${expected_top_owner})" >&2
    exit 1
  }

  idle_drag_w="$(field drag-target w "$OUT_DIR/idle-app.log" "$idle_seq")"
  if [[ -n "$idle_drag_w" && "$idle_drag_w" -gt 0 ]]; then
    idle_drag_x="$(field drag-target local-x "$OUT_DIR/idle-app.log" "$idle_seq")"
    idle_drag_y="$(field drag-target local-y "$OUT_DIR/idle-app.log" "$idle_seq")"
    idle_drag_h="$(field drag-target h "$OUT_DIR/idle-app.log" "$idle_seq")"
    if (( idle_drag_x < welcome_x + welcome_w && welcome_x < idle_drag_x + idle_drag_w \
          && idle_drag_y < welcome_y + welcome_h && welcome_y < idle_drag_y + idle_drag_h )); then
      echo "a drag target was published under the welcome surface" >&2
      exit 1
    fi
  fi
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  # An update that can be installed is offered over the player.
  timeout 300s env OKP_DEBUG_INTERACTIONS=1 OKP_SETTINGS_UPDATE_PREVIEW=available "$BINARY" \
    >"$OUT_DIR/update-app.log" 2>&1 &
  app_pid=$!
  wait_for_plane "$OUT_DIR/update-app.log" update || {
    echo "the player does not show the update it can install" >&2
    tail -n 60 "$OUT_DIR/update-app.log" >&2
    exit 1
  }
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  # Compact mode floats its own controls over the video, the play button in the middle of
  # it. Those planes must be reported too, or the drag target would cover a control.
  timeout 300s env OKP_DEBUG_INTERACTIONS=1 OKP_START_COMPACT=1 "$BINARY" "$FIXTURE" \
    >"$OUT_DIR/compact-app.log" 2>&1 &
  app_pid=$!
  wait_for_marker "$OUT_DIR/compact-app.log" 'load-step=playing' || true # judged below
  compact_window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/compact-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$compact_window_id" >/dev/null 2>&1 || true
  if compact_seq="$(wait_for_settled_compact "$OUT_DIR/compact-app.log" "$compact_window_id")"; then
    :
  else
    status=$?
    if (( status == 2 )); then
      echo "the compact geometry record never settled" >&2
    else
      echo "no compact geometry record with interactive Play was published" >&2
    fi
    tail -n 60 "$OUT_DIR/compact-app.log" >&2
    exit 1
  fi
  for _ in $(seq 1 100); do
    compact_state="$(xprop -id "$compact_window_id" _NET_WM_STATE 2>/dev/null || true)"
    [[ "$compact_state" == *_NET_WM_STATE_ABOVE* ]] && break
    sleep 0.1
  done
  [[ "$compact_state" == *_NET_WM_STATE_ABOVE* ]] || {
    echo "the compact window does not stay above other windows: $compact_state" >&2
    exit 1
  }
  compact_verdict="$(compact_overlap_verdict "$OUT_DIR/compact-app.log" "$compact_seq")" || {
    printf '%s\n' "$compact_verdict" >&2
    echo "the compact drag target overlaps the compact play control" >&2
    exit 1
  }
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  # The quiet run must reach playback before its silence counts: wait for the file-loaded
  # marker (a plain log line, independent of the geometry diagnostic) instead of a sleep.
  timeout 300s env OKP_DEBUG_IDLE_RETURN_SMOKE=1 "$BINARY" "$FIXTURE" >"$OUT_DIR/quiet-app.log" 2>&1 &
  app_pid=$!
  quiet_window_id="$(wait_for_window)" || {
    cat "$OUT_DIR/quiet-app.log" >&2
    exit 1
  }
  xdotool windowactivate "$quiet_window_id" >/dev/null 2>&1 || true
  wait_for_marker "$OUT_DIR/quiet-app.log" 'idle-return-smoke: file-loaded' || {
    echo "the media fixture never loaded for the quiet run" >&2
    cat "$OUT_DIR/quiet-app.log" >&2
    exit 1
  }
  xdotool mousemove --window "$quiet_window_id" "$center_x" "$center_y" click 1
  # Proving absence needs an observation window; with the diagnostic on, the reporter
  # samples every 100 ms, so one second covers ten samples after the press.
  sleep 1
  quiet_lines="$(grep -c 'interaction: geometry' "$OUT_DIR/quiet-app.log" || true)"
  (( quiet_lines == 0 )) || {
    echo "the geometry diagnostic published $quiet_lines lines without OKP_DEBUG_INTERACTIONS" >&2
    exit 1
  }
  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""

  if awk '/panicked at|fatal runtime error|Aborted|core dumped/ { print FILENAME ":" FNR ":" $0; found = 1 } END { exit !found }' \
      "$OUT_DIR/app.log" "$OUT_DIR/idle-app.log" "$OUT_DIR/lyrics-app.log" \
      "$OUT_DIR/compact-app.log" "$OUT_DIR/quiet-app.log"; then
    echo "window-geometry smoke observed a fatal process diagnostic" >&2
    exit 1
  fi

  printf '%s\n' \
    "reported_client_size=${reported_width}x${reported_height}" \
    "server_client_size=${actual_width}x${actual_height}" \
    "video_plane=${video_w}x${video_h}+${video_x},${video_y}" \
    "drag_target=${drag_w}x${drag_h}+${drag_x},${drag_y}" \
    "aim_point=${center_x},${center_y}" \
    'aimed_press_reached_video=pass' \
    "$compact_verdict" \
    'compact_drag_target_clears_controls=pass' \
    "welcome_plane=${welcome_w}x${welcome_h}+${welcome_x},${welcome_y}" \
    'welcome_surface_owns_the_idle_window=pass' \
    "titlebar_point_owner=${titlebar_owner}" \
    "lyrics_plane=${lyrics_w}x${lyrics_h}+${lyrics_x},${lyrics_y}" \
    'lyrics_surface_owns_the_video_area=pass' \
    'silent_without_diagnostic=pass' \
    'fatal_diagnostics=absent' >"$OUT_DIR/results.txt"
  exit 0
fi

BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-window-geometry-smoke}"
# Alone in its folder and longer than the check: subtest.mkv and the two clips beside it are over in
# 11 s, and Home comes instead.
FIXTURE="$OUT_DIR/media/window-geometry-300s.mkv"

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

echo "Window-geometry smoke passed. Results: $OUT_DIR/results.txt"
