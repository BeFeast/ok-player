#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-seek-preview-smoke}"

for tool in xvfb-run dbus-run-session ffmpeg ffprobe xfwm4 xdotool xwininfo import python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

# Exercise the production hover path with a real, deterministic video. The old
# fixture-only hook proved popover styling but never delivered pointer motion,
# launched ffmpeg, or refreshed a stationary card when the worker completed.
ffmpeg \
  -hide_banner \
  -loglevel error \
  -f lavfi \
  -i 'testsrc2=size=640x360:rate=30' \
  -t 300 \
  -c:v libx264 \
  -preset ultrafast \
  -pix_fmt yuv420p \
  -g 30 \
  -an \
  -y \
  "$OUT_DIR/seek-preview.mp4"

if [[ -z "${__EGL_VENDOR_LIBRARY_FILENAMES:-}" && -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]]; then
  export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
fi
export LIBGL_ALWAYS_SOFTWARE=1

xvfb_args=(-a)
if [[ -n "${OKP_XVFB_SERVER_NUM:-}" ]]; then
  xvfb_args=(-n "$OKP_XVFB_SERVER_NUM")
fi

if ! xvfb-run "${xvfb_args[@]}" --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" "$ROOT/scripts/smoke-wait.sh" >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"
source "$3"

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export GTK_A11Y=none
export OKP_FIXED_VIEWPORT_SMOKE=1
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export OKP_DEBUG_INTERACTIONS=1
export OKP_SKIP_UPDATE_CHECK=1
export XDG_CACHE_HOME="$OUT_DIR/cache"
export XDG_CONFIG_HOME="$OUT_DIR/config"
export XDG_STATE_HOME="$OUT_DIR/state"
export OKP_DISABLE_MPRIS=1
export OKP_DEBUG_PLAYLIST_SMOKE=1

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
wm_pid=$!
# Bind app_pid before installing the trap so cleanup stays safe under `set -u`
# if setup exits before the app launches.
app_pid=""

cleanup() {
  [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null || true
  kill "$wm_pid" 2>/dev/null || true
}
trap cleanup EXIT

sleep 1
OKP_SKIP_OPEN_INSTALLER=1 \
OKP_SKIP_DEB_SELF_INSTALL=1 \
OKP_PLAYBACK_FRAME_PREVIEW=dark \
timeout 300s "$BINARY" "$OUT_DIR/seek-preview.mp4" >"$OUT_DIR/app.log" 2>&1 &
app_pid=$!
smoke_stamp "$app_pid" "$OUT_DIR/app.log" 'interaction: chrome revealed=' "$OUT_DIR/panel.txt"

deadline=$((SECONDS + 120))
until grep -Fq 'playlist-smoke: file-loaded seek-preview.mp4' "$OUT_DIR/app.log"; do
  (( SECONDS < deadline ))
  sleep 0.1
done
xdotool search --name "OK Player" >"$OUT_DIR/window.ids"
window_id="$(head -n1 "$OUT_DIR/window.ids")"

# Reveal the OSC, then move inside the seek scale from its published geometry.
xdotool mousemove --window "$window_id" 400 400
timeline_place() {
  awk '/geometry part=osc-timeline-0 .*interactive=1/ {
    delete fields
    for (i = 1; i <= NF; i++) {
      split($i, pair, "=")
      fields[pair[1]] = pair[2]
    }
    if (fields["w"] > 0 && fields["h"] > 0) {
      x = int(fields["local-x"] + fields["w"] / 2)
      y = int(fields["local-y"] + fields["h"] / 2)
    }
  } END { if (x > 0 && y > 0) print x, y; exit !(x > 0 && y > 0) }' "$OUT_DIR/app.log"
}
# The first frames are the work of the machine. What the pointer brings after that is not.
smoke_wait 'the place of the timeline' "$app_pid" timeline_place >/dev/null
for attempt in $(seq 1 35); do
  coords="$(timeline_place || true)"
  if [[ -n "$coords" ]]; then
    read -r seek_x seek_y <<< "$coords"
    xdotool mousemove --window "$window_id" "$((seek_x + attempt % 3))" "$seek_y"
    rests_since="$(smoke_now_ms)"
    if grep -Fq 'interaction: seek-hover=shown' "$OUT_DIR/app.log"; then
      break
    fi
  fi
  sleep 0.15
done
if ! grep -Fq 'interaction: seek-hover=shown' "$OUT_DIR/app.log"; then
  echo 'Pointer did not activate the seek preview' >&2
  exit 1
fi
# The card goes away with the controls, so keep the pointer alive until the worker replies.
for attempt in $(seq 1 300); do
  grep -Fq 'interaction: seek-thumbnail=shown' "$OUT_DIR/app.log" && break
  xdotool mousemove --window "$window_id" "$((seek_x + attempt % 2 * 3))" "$seek_y"
  rests_since="$(smoke_now_ms)"
  sleep 0.2
done
grep -Fq 'interaction: seek-thumbnail=shown' "$OUT_DIR/app.log" || {
  echo 'The seek preview never got its frame' >&2
  exit 1
}
import -window "$window_id" "$OUT_DIR/card.png"
# A real pointer left on the timeline must not hold the controls up, or bring them back (#1565). The
# player hides them 2.5 s after the last motion.
hidden() { [[ "$(tail -n1 "$OUT_DIR/panel.txt")" == *'revealed=false' ]]; }
smoke_wait 'the controls hide' "$app_pid" hidden || {
  echo 'The controls stayed up under a resting pointer' >&2
  exit 1
}
hidden_at="$(tail -n1 "$OUT_DIR/panel.txt" | cut -d' ' -f1)"
echo "controls_hidden_after_ms=$((hidden_at - rests_since))"
if ((hidden_at - rests_since > 6000)); then
  echo "The controls stayed up under a resting pointer for $((hidden_at - rests_since)) ms" >&2
  exit 1
fi
sleep 2
if ! hidden || [[ "$(tail -n1 "$OUT_DIR/panel.txt" | cut -d' ' -f1)" != "$hidden_at" ]]; then
  echo 'The controls came back under a resting pointer' >&2
  exit 1
fi

xwininfo -root -tree >"$OUT_DIR/tree.txt"
xwininfo -id "$window_id" >"$OUT_DIR/window.xwininfo"
# Capture both the desktop and the main window: the preview is now composed in
# the player overlay, while the root image remains useful for z-order diagnosis.
import -window root "$OUT_DIR/root.png"
import -window "$window_id" "$OUT_DIR/window.png"

width="$(awk '/Width:/ { print $2; exit }' "$OUT_DIR/window.xwininfo")"
height="$(awk '/Height:/ { print $2; exit }' "$OUT_DIR/window.xwininfo")"
border="$(awk '/Border width:/ { print $3; exit }' "$OUT_DIR/window.xwininfo")"
state="$(awk -F': ' '/Map State:/ { print $2; exit }' "$OUT_DIR/window.xwininfo")"

if [[ "$width" != "1280" || "$height" != "800" || "$border" != "0" || "$state" != "IsViewable" ]]; then
  echo "Unexpected main window geometry: ${width}x${height}, border=${border}, state=${state}" >&2
  exit 1
fi

# Assert the GTK card received the worker's frame; card.png shows it.
grep -Fq 'interaction: seek-hover=shown' "$OUT_DIR/app.log"
grep -Fq 'interaction: seek-thumbnail=shown' "$OUT_DIR/app.log"

thumbnail_path="$(python3 - "$XDG_CACHE_HOME" <<'PYTHON'
from pathlib import Path
import sys
print(next(Path(sys.argv[1]).glob("ok-player/chapter-thumbnails/*/hover/*.jpg"), ""))
PYTHON
)"
if [[ -z "$thumbnail_path" ]]; then
  echo "Seek hover did not generate a cached thumbnail" >&2
  exit 1
fi
thumbnail_geometry="$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height   -of csv=s=x:p=0 "$thumbnail_path")"
if [[ "$thumbnail_geometry" != "144x80" && "$thumbnail_geometry" != "144x81" ]]; then
  echo "Unexpected seek thumbnail geometry: $thumbnail_geometry" >&2
  exit 1
fi
SMOKE
then
  echo "Seek preview smoke failed. Session log: $OUT_DIR/session.log" >&2
  tail -40 "$OUT_DIR/session.log" >&2
  [[ ! -f "$OUT_DIR/app.log" ]] || tail -60 "$OUT_DIR/app.log" >&2
  exit 1
fi

echo "Seek preview smoke passed. Screenshot: $OUT_DIR/root.png"
