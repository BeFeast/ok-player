#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-shift-resize-smoke}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo xprop awk; do
  command -v "$tool" >/dev/null 2>&1 || { echo "Missing required tool: $tool" >&2; exit 127; }
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

status=0
env __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 \
  xvfb-run -a --server-args='-screen 0 1600x1000x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$ROOT/scripts/smoke-wait.sh" >"$OUT_DIR/session.log" 2>&1 <<'SMOKE' || status=$?
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
source "$3"
export GDK_BACKEND=x11
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
wm_pid=$!
cleanup() {
  [[ -n "${app_pid:-}" ]] && kill "$app_pid" 2>/dev/null || true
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

OKP_WINDOW_SIZE=1120x680 OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1 \
  OKP_DEBUG_WINDOW_RESIZE=1 timeout 90s "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!

window_id=""
for _ in $(seq 1 300); do
  while IFS= read -r candidate; do
    [[ -n "$candidate" ]] || continue
    info="$(xwininfo -id "$candidate" 2>/dev/null || true)"
    width="$(awk '/Width:/ { print $2; exit }' <<<"$info")"
    height="$(awk '/Height:/ { print $2; exit }' <<<"$info")"
    state="$(awk -F': ' '/Map State:/ { print $2; exit }' <<<"$info")"
    if [[ "$width" == "1120" && "$height" == "680" && "$state" == "IsViewable" ]]; then
      window_id="$candidate"
      break 2
    fi
  done < <(xdotool search --name 'OK Player' 2>/dev/null || true)
  sleep 0.1
done
[[ -n "$window_id" ]] || { echo "Main window did not appear" >&2; exit 1; }
sleep 1

geometry() {
  xwininfo -id "$window_id" | awk '/Width:/ { w=$2 } /Height:/ { h=$2 } END { print w, h }'
}

now_ms() {
  local micro="${EPOCHREALTIME/[.,]/}"
  echo "$((micro / 1000))"
}

# The size once it is another one than "$1 $2". A busy machine takes its time for the next frame,
# but a window that follows after more than 10 s is broken for a viewer: the size is then returned
# as it was.
next_geometry() {
  local size started
  started="$(now_ms)"
  while true; do
    size="$(geometry)"
    if (($(now_ms) - started > 10000)); then
      size="$1 $2"
      break
    fi
    [[ "$size" == "$1 $2" ]] || break
    sleep 0.05
  done
  echo "$size"
}

read -r start_w start_h < <(geometry)
xdotool windowactivate --sync "$window_id"
xdotool mousemove --sync --window "$window_id" "$((start_w - 3))" "$((start_h - 3))"
sleep 0.2
xdotool keydown Shift_L
sleep 0.1
xdotool mousedown 1
# The player measures from where the pointer is when it takes the press. A move that comes before
# that is not part of the resize.
smoke_wait "the player takes the corner (resize session begin)" "$app_pid" \
  smoke_file_has "$OUT_DIR/app.log" 'resize session begin ' || {
  xdotool mouseup 1
  exit 1
}

previous_w=$start_w
previous_h=$start_h
: >"$OUT_DIR/locked-samples.txt"
steps_ms=()
# Not along the diagonal of the window: there a resize without the lock keeps the shape too.
for _ in 1 2 3 4; do
  moved_at="$(now_ms)"
  xdotool mousemove_relative --sync -- -40 -8
  read -r width height < <(next_geometry "$previous_w" "$previous_h")
  steps_ms+=("$(($(now_ms) - moved_at))")
  echo "steps_ms=${steps_ms[*]}"
  printf '%s %s\n' "$width" "$height" >>"$OUT_DIR/locked-samples.txt"
  (( width < previous_w && height < previous_h )) || {
    echo "Locked resize was not monotonic: ${previous_w}x${previous_h} -> ${width}x${height}" >&2
    exit 1
  }
  awk -v w="$width" -v h="$height" -v sw="$start_w" -v sh="$start_h" \
    'BEGIN { expected=sw/sh; actual=w/h; d=actual-expected; if (d<0) d=-d; exit !(d <= 0.01) }' || {
      echo "Aspect drifted during locked resize: ${width}x${height}" >&2
      exit 1
    }
  previous_w=$width
  previous_h=$height
done

xdotool keyup Shift_L
moved_at="$(now_ms)"
xdotool mousemove_relative --sync -- 0 40
read -r released_w released_h < <(next_geometry "$previous_w" "$previous_h")
steps_ms+=("$(($(now_ms) - moved_at))")
xdotool mouseup 1
printf 'start=%sx%s\nlocked=%sx%s\nreleased=%sx%s\nsteps_ms=%s\n' \
  "$start_w" "$start_h" "$previous_w" "$previous_h" "$released_w" "$released_h" \
  "${steps_ms[*]}" | tee "$OUT_DIR/geometry.txt"

(( released_w == previous_w && released_h > previous_h )) || {
  echo "Shift release did not continue freeform from the reached size: locked=${previous_w}x${previous_h} released=${released_w}x${released_h}" >&2
  exit 1
}
SMOKE

if (( status != 0 )); then
  cat "$OUT_DIR/session.log" "$OUT_DIR/app.log" >&2 2>/dev/null || true
  exit "$status"
fi

grep '^steps_ms=' "$OUT_DIR/geometry.txt"
echo "Shift-resize X11 smoke passed: $OUT_DIR"
