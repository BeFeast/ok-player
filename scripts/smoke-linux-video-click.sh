#!/usr/bin/env bash
# Real-mpv video click smoke for CI (#1182). It needs no image tooling: every
# verdict comes from the interaction log the player writes under
# OKP_DEBUG_INTERACTIONS, the presentation evidence log (OKP_PRESENT_LOG) and
# the window geometry the X server reports.
#
#   * input is sent only once playback is really running: time_pos advances and
#     frames are presented on the backend the player chose;
#   * a single click is committed within 250 ms of the player seeing the
#     release (the player's own delay, from its CLOCK_MONOTONIC stamps); the
#     input delivery time and the end-to-end time are measured and reported
#     separately;
#   * the click really pauses: the controls show paused and time_pos stops;
#   * a second single click resumes: time_pos moves again;
#   * a double-click undoes its own first-click toggle, enters fullscreen and
#     leaves playback running.
#
# smoke-linux-playback-interactions.sh keeps the full pixel-based checks.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-video-click-smoke}"
FIXTURE="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"
PROBE="$ROOT/scripts/presentation-playback-probe.py"
LATENCY_LIMIT_MS="${OKP_CLICK_LATENCY_LIMIT_MS:-250}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done
[[ -x "$BINARY" ]] || { echo "Missing executable: $BINARY" >&2; exit 127; }
[[ -f "$FIXTURE" ]] || { echo "Missing media fixture: $FIXTURE" >&2; exit 127; }

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

xvfb_args=(-a)
if [[ -n "${OKP_XVFB_SERVER_NUM:-}" ]]; then
  xvfb_args=(-n "$OKP_XVFB_SERVER_NUM")
fi

if ! env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run "${xvfb_args[@]}" --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" "$LATENCY_LIMIT_MS" "$PROBE" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
LATENCY_LIMIT_MS="$4"
PROBE="$5"
LOG="$OUT_DIR/app.log"
PRESENT_LOG="$OUT_DIR/presentation.jsonl"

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
export OKP_PRESENT_LOG="$PRESENT_LOG"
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

now_ns() { python3 -I -c 'import time; print(time.monotonic_ns())'; }
count() { grep -c -- "$1" "$LOG" || true; }
# The value of key=$2 on the newest log line containing $1.
field() { grep -- "$1" "$LOG" | tail -n 1 | tr ' ' '\n' | sed -n "s/^$2=//p"; }
# The play/pause state the controls last showed: true, false or empty.
shown_paused() { field 'interaction: play-button paused=' paused; }
fail() {
  echo "$1" >&2
  tail -n 40 "$LOG" >&2
  tail -n 8 "$PRESENT_LOG" >&2 2>/dev/null || true
  exit 1
}

# Wait up to $2 seconds for the controls to show paused=$1.
wait_shown_paused() {
  local want="$1" tries=$(( $2 * 20 ))
  for _ in $(seq 1 "$tries"); do
    [[ "$(shown_paused)" == "$want" ]] && return 0
    sleep 0.05
  done
  return 1
}

# Wait up to $1 seconds for a presentation probe verdict.
wait_probe() {
  local tries=$(( $1 * 10 )); shift
  for _ in $(seq 1 "$tries"); do
    python3 -I "$PROBE" "$@" "$PRESENT_LOG" >/dev/null 2>&1 && return 0
    sleep 0.1
  done
  return 1
}
probe() { local command="$1"; shift; python3 -I "$PROBE" "$command" "$PRESENT_LOG" "$@"; }
probe_wait() {
  local seconds="$1" command="$2"; shift 2
  for _ in $(seq 1 $(( seconds * 10 ))); do
    probe "$command" "$@" >/dev/null 2>&1 && return 0
    sleep 0.1
  done
  return 1
}

timeout 90s "$BINARY" "$FIXTURE" >"$LOG" 2>&1 &
app_pid=$!
window_id=""
for _ in $(seq 1 150); do
  window_id="$(xdotool search --name 'OK Player' 2>/dev/null | head -n1 || true)"
  [[ -n "$window_id" ]] && break
  sleep 0.1
done
[[ -n "$window_id" ]] || fail "player window never appeared"
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true

# Playback must really run before any input: time_pos advances and frames are
# presented, whichever backend the player chose.
probe_wait 30 ready || fail "playback never became ready (time_pos and presented frames)"
backend="$(probe ready)"
wait_shown_paused false 5 || fail "the controls never showed playing"
xdotool mousemove --window "$window_id" 560 330
sleep 0.5

# One click. Three times are kept apart:
#   input      xdotool start -> the player sees the release (X server, GTK)
#   player     release -> play/pause committed to libmpv (gated)
#   end-to-end xdotool start -> committed (reported)
commits_before="$(count 'interaction: video-single-click-committed')"
started_ns="$(now_ns)"
xdotool click 1
for _ in $(seq 1 100); do
  (( $(count 'interaction: video-single-click-committed') > commits_before )) && break
  sleep 0.05
done
(( $(count 'interaction: video-single-click-committed') > commits_before )) \
  || fail "a single click never committed a play/pause toggle"
committed_ns="$(field 'interaction: video-single-click-committed' t_ns)"
released_ns="$(field 'interaction: video-single-click-committed' released_t_ns)"
[[ -n "$committed_ns" && -n "$released_ns" ]] || fail "the commit line carries no monotonic stamps"
player_ms=$(( (committed_ns - released_ns) / 1000000 ))
input_ms=$(( (released_ns - started_ns) / 1000000 ))
end_to_end_ms=$(( (committed_ns - started_ns) / 1000000 ))
echo "click timing: input=${input_ms}ms player=${player_ms}ms end_to_end=${end_to_end_ms}ms backend=$backend"
(( player_ms <= LATENCY_LIMIT_MS )) \
  || fail "single click committed play/pause ${player_ms} ms after the release (limit ${LATENCY_LIMIT_MS} ms; input ${input_ms} ms, end-to-end ${end_to_end_ms} ms)"

# The pause is real: the controls show it and time_pos stops.
wait_shown_paused true 2 || fail "a single click did not show paused"
pause_settled_ns=$(( committed_ns + 300000000 ))
probe_wait 5 frozen "$pause_settled_ns" 600 \
  || fail "time_pos kept moving after the pause: $(probe frozen "$pause_settled_ns" 600 || true)"

# A second, separate click resumes playback and time_pos moves again.
commits_before="$(count 'interaction: video-single-click-committed')"
xdotool click 1
wait_shown_paused false 3 || fail "a second single click did not show playing"
resumed_ns="$(field 'interaction: video-single-click-committed' t_ns)"
(( $(count 'interaction: video-single-click-committed') > commits_before )) \
  || fail "the second click did not commit a toggle"
probe_wait 5 advancing "$resumed_ns" 0.4 \
  || fail "time_pos did not move after the resume: $(probe advancing "$resumed_ns" 0.4 || true)"

# Double-click: the first click toggles, the second undoes it and enters
# fullscreen, so playback keeps running.
commits_before_double="$(count 'interaction: video-single-click-committed')"
undos_before_double="$(count 'interaction: video-double-click-undo-play-pause')"
fullscreen_before="$(count 'interaction: video-double-click-fullscreen')"
xdotool click --repeat 2 --delay 100 1
sleep 1.5
fs_width="$(xwininfo -id "$window_id" | awk '/Width:/ {print $2; exit}')"
fs_height="$(xwininfo -id "$window_id" | awk '/Height:/ {print $2; exit}')"
[[ "$fs_width" == 1280 && "$fs_height" == 900 ]] \
  || fail "double click did not enter fullscreen: ${fs_width}x${fs_height}"
(( $(count 'interaction: video-double-click-fullscreen') == fullscreen_before + 1 )) \
  || fail "double-click fullscreen intent was not observed exactly once"
double_commits=$(( $(count 'interaction: video-single-click-committed') - commits_before_double ))
double_undos=$(( $(count 'interaction: video-double-click-undo-play-pause') - undos_before_double ))
(( double_commits == 1 && double_undos == 1 )) \
  || fail "double click did not undo exactly its own first-click toggle: commits=$double_commits undos=$double_undos"
wait_shown_paused false 2 || fail "double click left the controls paused"
after_double_ns="$(now_ns)"
probe_wait 5 advancing "$after_double_ns" 0.4 \
  || fail "double click left playback stopped: $(probe advancing "$after_double_ns" 0.4 || true)"

xdotool key --clearmodifiers Escape
sleep 0.5

printf '%s\n' \
  "backend=$backend" \
  "single_click_player_ms=$player_ms" \
  "single_click_player_limit_ms=$LATENCY_LIMIT_MS" \
  "single_click_input_ms=$input_ms" \
  "single_click_end_to_end_ms=$end_to_end_ms" \
  "single_click_pause=pass" \
  "single_click_resume=pass" \
  "double_click_fullscreen=pass" \
  "double_click_keeps_playing=pass" >"$OUT_DIR/results.txt"
SMOKE
then
  cat "$OUT_DIR/session.log" >&2
  exit 1
fi

cat "$OUT_DIR/results.txt"
