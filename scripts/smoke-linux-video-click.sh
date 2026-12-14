#!/usr/bin/env bash
# Real-mpv video click smoke for CI (#1182). It needs no image tooling: every
# verdict comes from the interaction log the player writes under
# OKP_DEBUG_INTERACTIONS and from the window geometry the X server reports.
#
#   * a single click toggles play/pause within 250 ms of the release, and the
#     controls then show the paused state libmpv reports;
#   * a second single click resumes playback;
#   * a double-click undoes its own first-click toggle, enters fullscreen and
#     leaves playback running.
#
# smoke-linux-playback-interactions.sh keeps the full pixel-based checks.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-video-click-smoke}"
FIXTURE="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"
LATENCY_LIMIT_MS="${OKP_CLICK_LATENCY_LIMIT_MS:-250}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo; do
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
  dbus-run-session -- bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" "$LATENCY_LIMIT_MS" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
LATENCY_LIMIT_MS="$4"
LOG="$OUT_DIR/app.log"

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

count() { grep -c -- "$1" "$LOG" || true; }
# The play/pause state the controls last showed: true, false or empty.
shown_paused() { sed -n 's/^interaction: play-button paused=\(true\|false\)$/\1/p' "$LOG" | tail -n 1; }
fail() { echo "$1" >&2; tail -n 40 "$LOG" >&2; exit 1; }

# Wait up to $2 seconds for the controls to show paused=$1.
wait_shown_paused() {
  local want="$1" tries=$(( $2 * 20 ))
  for _ in $(seq 1 "$tries"); do
    [[ "$(shown_paused)" == "$want" ]] && return 0
    sleep 0.05
  done
  return 1
}

timeout 60s "$BINARY" "$FIXTURE" >"$LOG" 2>&1 &
app_pid=$!
window_id=""
for _ in $(seq 1 100); do
  window_id="$(xdotool search --name 'OK Player' 2>/dev/null | head -n1 || true)"
  [[ -n "$window_id" ]] && break
  sleep 0.1
done
[[ -n "$window_id" ]] || fail "player window never appeared"
xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
wait_shown_paused false 15 || fail "playback never started"
sleep 1

# One click: the toggle is committed at the release, not after the desktop
# double-click interval, and the controls then show libmpv's paused state.
xdotool mousemove --window "$window_id" 560 330
sleep 0.5
released_before="$(count 'interaction: video-single-click-released')"
commits_before="$(count 'interaction: video-single-click-committed')"
started_ns="$(date +%s%N)"
xdotool click 1
latency_ms=""
for _ in $(seq 1 300); do
  if (( $(count 'interaction: video-single-click-committed') > commits_before )); then
    latency_ms=$(( ($(date +%s%N) - started_ns) / 1000000 ))
    break
  fi
  sleep 0.01
done
[[ -n "$latency_ms" ]] || fail "a single click never committed a play/pause toggle"
(( latency_ms <= LATENCY_LIMIT_MS )) \
  || fail "single click committed play/pause after ${latency_ms} ms (limit ${LATENCY_LIMIT_MS} ms)"
(( $(count 'interaction: video-single-click-released') > released_before )) \
  || fail "the click never reached the video surface"
wait_shown_paused true 2 || fail "a single click did not pause playback"

# A second, separate click resumes playback.
sleep 1
xdotool click 1
wait_shown_paused false 2 || fail "a second single click did not resume playback"
sleep 1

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
wait_shown_paused false 2 || fail "double click left playback paused"

xdotool key --clearmodifiers Escape
sleep 0.5

printf '%s\n' \
  "single_click_latency_ms=$latency_ms" \
  "single_click_latency_limit_ms=$LATENCY_LIMIT_MS" \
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
