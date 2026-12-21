#!/usr/bin/env bash
# X11/Xvfb regression for the idle geometry after closing media from compact mode
# (#723, #728).
#
# Compact mode auto-exits once media closes, and only then can the geometry the media
# borrowed be given back. The shell therefore defers the restore and retries it on the
# polls that follow (`restore_still_pending` in mpv_bridge.rs). The rule that says "wait"
# lives in okp-core and is unit tested, but a test that flips its argument by hand cannot
# notice the retry being deleted: the window would stay at the geometry compact mode left
# it in. This drives the real shell through the whole sequence and reads the window the
# window manager reports.
#
# usage: smoke-linux-compact-close-geometry.sh [BINARY] [OUT_DIR]
# Exit 0 = the window returned to its pre-playback geometry; 1 = it did not.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-compact-close-geometry-smoke}"
FIXTURE="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"

for tool in Xvfb dbus-run-session gdbus xauth flock mcookie xfwm4 xdotool xwininfo awk timeout grep; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done
[[ -x "$BINARY" ]] || { echo "Missing executable: $BINARY" >&2; exit 127; }
[[ -f "$FIXTURE" ]] || { echo "Missing media fixture: $FIXTURE" >&2; exit 127; }
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

set +e
env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  "$ROOT/scripts/run-linux-isolated-xvfb-session.sh" \
  "$OUT_DIR/xvfb-session.txt" "$OUT_DIR/xvfb.log" \
  '-screen 0 1920x1080x24 -nolisten tcp' \
  "$ROOT/scripts/run-linux-isolated-dbus-session.sh" "$OUT_DIR/dbus-session.txt" \
  bash -s -- "$BINARY" "$FIXTURE" "$OUT_DIR" \
    >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
FIXTURE="$2"
OUT_DIR="$3"
LOG="$OUT_DIR/app.log"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export LIBGL_ALWAYS_SOFTWARE=1
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CACHE_HOME="$OUT_DIR/cache"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
# The production fit, not a fixed viewport: the geometry the media borrows is the point.
export OKP_DISABLE_MPRIS=1
export OKP_SKIP_OPEN_INSTALLER=1
export OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_SKIP_UPDATE_CHECK=1
export OKP_DEBUG_WINDOW_FIT=1
export OKP_DEBUG_IDLE_RETURN_SMOKE=1

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm.log" 2>&1 &
wm_pid=$!
app_pid=""
cleanup() {
  [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null || true
  kill "$wm_pid" 2>/dev/null || true
}
trap cleanup EXIT

wm_ready=false
for _ in $(seq 1 600); do
  state="$(xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null || true)"
  if [[ "$state" =~ window\ id\ \#\ 0x[1-9a-fA-F][0-9a-fA-F]* ]]; then
    wm_ready=true
    break
  fi
  sleep 0.05
done
[[ "$wm_ready" == true ]] || {
  echo "Timed out waiting for Xfwm readiness" >&2
  exit "${OKP_SESSION_INFRA_EXIT_CODE:-75}"
}

window_size() {
  xwininfo -id "$1" 2>/dev/null | awk '/Width:/ { w = $2 } /Height:/ { h = $2 } END { if (w != "") print w "x" h }'
}

wait_for_size() {
  local expected="$1" attempts="$2" size=""
  for _ in $(seq 1 "$attempts"); do
    size="$(window_size "$window_id")"
    [[ "$size" == "$expected" ]] && return 0
    sleep 0.25
  done
  return 1
}

wait_for_log() {
  local pattern="$1" attempts="$2"
  for _ in $(seq 1 "$attempts"); do
    grep -q -E -e "$pattern" "$LOG" && return 0
    kill -0 "$app_pid" 2>/dev/null || return 1
    sleep 0.25
  done
  return 1
}

fail() {
  echo "$1" >&2
  echo "--- app log (tail)" >&2
  tail -n 60 "$LOG" >&2 || true
  exit 1
}

timeout 120s "$BINARY" "$FIXTURE" >"$LOG" 2>&1 &
app_pid=$!

window_id=""
for _ in $(seq 1 120); do
  window_id="$(xdotool search --onlyvisible --name 'OK Player' 2>/dev/null | tail -n1 || true)"
  [[ -n "$window_id" ]] && break
  sleep 0.25
done
[[ -n "$window_id" ]] || fail "OK Player never showed a window"

# The geometry the window had before the media borrowed it, as the shell remembers it.
wait_for_log 'window fit remembers idle geometry: [0-9]+x[0-9]+' 120 \
  || fail "the shell never recorded a pre-playback geometry"
idle_geometry="$(sed -n 's/.*window fit remembers idle geometry: \([0-9]*x[0-9]*\).*/\1/p' "$LOG" | head -n1)"
[[ -n "$idle_geometry" ]] || fail "could not read the remembered idle geometry"

# Let the media fit land first, so compact mode captures the fitted geometry and not the
# idle one: only then does leaving compact mode and returning to idle differ.
wait_for_log 'window fit configure: ' 120 || fail "the window never fitted to the media"
fit_geometry="$(sed -n 's/.*window fit configure: .*target=\([0-9]*x[0-9]*\)+.*/\1/p' "$LOG" | tail -n1)"
[[ -n "$fit_geometry" ]] || fail "could not read the fit target"
[[ "$fit_geometry" != "$idle_geometry" ]] || fail "the media fit equals the idle geometry; the scenario proves nothing"
wait_for_size "$fit_geometry" 120 || fail "the window never reached the fit ${fit_geometry} (is $(window_size "$window_id"))"
sleep 1
gdbus call --session --dest com.befeast.okplayer \
  --object-path /com/befeast/okplayer/window/1 \
  --method org.gtk.Actions.Activate compact-mode '[]' '{}' >"$OUT_DIR/compact-activate.log" 2>&1 \
  || fail "could not activate compact mode over D-Bus: $(cat "$OUT_DIR/compact-activate.log")"
wait_for_size 480x270 120 || fail "compact mode was never entered (window is $(window_size "$window_id"))"
compact_geometry="$(window_size "$window_id")"

xdotool windowactivate "$window_id" >/dev/null 2>&1 || true
xdotool windowfocus "$window_id" >/dev/null 2>&1 || true
xdotool key --clearmodifiers x
wait_for_log 'idle-return-smoke: close-idle' 60 || fail "closing media from compact mode never reached the idle surface"
wait_for_log 'compact-mode-restore|window fit idle restore deferred' 60 \
  || fail "compact mode never auto-exited after the media closed"

if ! wait_for_size "$idle_geometry" 80; then
  fail "after closing media from compact mode the window is $(window_size "$window_id"), not the pre-playback ${idle_geometry}"
fi

printf '%s\n' \
  "idle_geometry_before_playback=${idle_geometry}" \
  "media_fit_geometry=${fit_geometry}" \
  "compact_geometry=${compact_geometry}" \
  "idle_geometry_after_compact_close=$(window_size "$window_id")" \
  "restore_deferred_observed=$(grep -c 'window fit idle restore deferred' "$LOG" || true)" \
  >"$OUT_DIR/results.txt"

if grep -q -E 'panicked at|fatal runtime error' "$LOG"; then
  fail "the shell reported a fatal diagnostic"
fi
SMOKE
session_status=$?
set -e
if (( session_status != 0 )); then
  echo "Compact-close geometry smoke failed. Session log: $OUT_DIR/session.log" >&2
  cat "$OUT_DIR/session.log" >&2
  exit "$session_status"
fi

echo "Compact-close geometry smoke passed. Results: $OUT_DIR/results.txt"
