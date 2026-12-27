#!/usr/bin/env bash
# Canonical Chapters / Up Next visual guard. Captures the established states plus
# the metadata-less interval fallback and its honest Detect chapters outcome at
# 1120x680, using the rendered GTK bounds to sample and click the panel.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-ok-player}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-side-panel-smoke}"

for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import rg; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool" >&2
    exit 127
  fi
done

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

if ! xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp -extension GLX' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT_DIR" >"$OUT_DIR/session.log" 2>&1 <<'SMOKE'
set -euo pipefail

BINARY="$1"
OUT_DIR="$2"

if command -v magick >/dev/null; then
  image_stats=magick
else
  image_stats=convert
fi
command -v "$image_stats" >/dev/null || { echo "Missing required tool: ImageMagick" >&2; exit 127; }

export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export OKP_SKIP_UPDATE_CHECK=1
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE
export XDG_STATE_HOME="$OUT_DIR/state"
export XDG_CONFIG_HOME="$OUT_DIR/config"

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
wm_pid=$!

kill_app() {
  [[ -n "${app_pid:-}" ]] && kill "$app_pid" 2>/dev/null || true
}
trap 'kill_app; kill "$wm_pid" 2>/dev/null || true' EXIT

sleep 1

# Read the latest reported window-local bounds of a GTK surface.
part_bounds() {
  awk -v prefix="interaction: geometry part=$1 " '
    index($0, prefix) == 1 {
      for (i = 1; i <= NF; i++) { split($i, pair, "="); value[pair[1]] = pair[2] }
      found = 1
    }
    END {
      if (!found || value["w"] <= 0 || value["h"] <= 0) exit 1
      printf "%.0f %.0f %.0f %.0f\n", value["local-x"], value["local-y"], value["w"], value["h"]
    }' "$OUT_DIR/app.log"
}

capture_state() {
  local fixture="$1" shot="$2" label="$3" substrate="$4"
  local bounds panel_x panel_y panel_w panel_h
  rm -f "$OUT_DIR/app.log" "$OUT_DIR/window.ids"
  OKP_OPEN_SIDE_PANEL_ON_STARTUP="$fixture" \
  OKP_SIDE_PANEL_PREVIEW_SUBSTRATE="$substrate" \
  OKP_IDLE_THEME=light \
  OKP_DEBUG_INTERACTIONS=1 \
  OKP_SKIP_OPEN_INSTALLER=1 \
  OKP_SKIP_DEB_SELF_INSTALL=1 \
  timeout 12s "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
  app_pid=$!

  sleep 5
  xdotool search --onlyvisible --name "^OK Player$" >"$OUT_DIR/window.ids" || true
  window_id="$(head -n1 "$OUT_DIR/window.ids" || true)"
  if [[ -z "$window_id" ]]; then
    echo "$label: main window did not appear" >&2
    cat "$OUT_DIR/app.log" >&2 || true
    exit 1
  fi

  xdotool windowsize "$window_id" 1120 680
  sleep 0.5
  xwininfo -id "$window_id" >"$OUT_DIR/${label}.xwininfo"
  width="$(awk '/Width:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  height="$(awk '/Height:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  border="$(awk '/Border width:/ { print $3; exit }' "$OUT_DIR/${label}.xwininfo")"
  state="$(awk -F': ' '/Map State:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  if [[ "$width" != "1120" || "$height" != "680" || "$border" != "0" || "$state" != "IsViewable" ]]; then
    echo "$label: unexpected main window geometry: ${width}x${height}, border=${border}, state=${state}" >&2
    exit 1
  fi

  if ! bounds="$(part_bounds side-panel)"; then
    echo "$label: the player did not report a side panel" >&2
    return 1
  fi
  read -r panel_x panel_y panel_w panel_h <<<"$bounds"
  if (( panel_x < width / 2 || panel_y <= 0 || panel_w <= 16 || panel_h <= 32 ||
        panel_x + panel_w > width || panel_y + panel_h >= height )); then
    echo "$label: side panel bounds are outside the expected right-hand area: $bounds" >&2
    return 1
  fi

  import -window "$window_id" "$shot"

  # The light panel should fill its reported bounds, inside the rounded edge.
  panel_mean="$("$image_stats" "$shot" -crop "$((panel_w - 16))x$((panel_h - 16))+$((panel_x + 8))+$((panel_y + 8))" -colorspace gray -format '%[fx:mean]' info:)"
  right_mean="$("$image_stats" "$shot" -crop "2x$((panel_h - 32))+$((panel_x + panel_w - 5))+$((panel_y + 16))" -colorspace gray -format '%[fx:mean]' info:)"
  if ! awk -v panel="$panel_mean" -v right="$right_mean" 'BEGIN { exit !(panel > 0.55 && right > 0.55) }'; then
    echo "$label: panel did not fill the canonical band: panel=${panel_mean} right=${right_mean}" >&2
    exit 1
  fi

  # Check the substrate outside the drawer and clear of its shadow.
  left_mean="$("$image_stats" "$shot" -crop "2x$((panel_h - 20))+$((panel_x / 2))+$((panel_y + 10))" -colorspace gray -format '%[fx:mean]' info:)"
  if [[ "$substrate" == "bright" ]]; then
    if ! awk -v left="$left_mean" 'BEGIN { exit !(left > 0.70) }'; then
      echo "$label: bright substrate proof failed: left=${left_mean}" >&2
      exit 1
    fi
  else
    if ! awk -v left="$left_mean" 'BEGIN { exit !(left < 0.20) }'; then
      echo "$label: dark substrate proof failed: left=${left_mean}" >&2
      exit 1
    fi
  fi

  content_min="$("$image_stats" "$shot" -crop "$((panel_w - 16))x$((panel_h - 20))+$((panel_x + 8))+$((panel_y + 10))" -colorspace gray -format '%[fx:minima]' info:)"
  if ! awk -v min="$content_min" 'BEGIN { exit !(min < 0.50) }'; then
    echo "$label: panel content looks blank: minima=${content_min}" >&2
    exit 1
  fi

  if [[ "$fixture" == "intervals" ]]; then
    local detect_x detect_y detect_w detect_h
    if ! bounds="$(part_bounds chapters-detect-0)"; then
      echo "$label: the player did not report a Detect chapters row" >&2
      return 1
    fi
    read -r detect_x detect_y detect_w detect_h <<<"$bounds"
    xdotool mousemove --window "$window_id" "$((detect_x + detect_w / 2))" "$((detect_y + detect_h / 2))" click 1
    sleep 1
    if ! rg -q '^interaction: chapter-detection=unavailable$' "$OUT_DIR/app.log"; then
      echo "$label: Detect chapters did not resolve to the honest unavailable state" >&2
      cat "$OUT_DIR/app.log" >&2 || true
      exit 1
    fi
    import -window "$window_id" "$OUT_DIR/intervals-toast.png"
  fi

  echo "$label: panel=${panel_x},${panel_y} ${panel_w}x${panel_h} material=${panel_mean} substrate=${left_mean}"
  kill_app
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
}

capture_state "chapters" "$OUT_DIR/chapters-populated.png" "chapters-populated" "dark"
capture_state "bookmarks" "$OUT_DIR/bookmarks.png" "bookmarks" "dark"
capture_state "up-next" "$OUT_DIR/up-next-populated.png" "up-next-populated" "dark"
capture_state "chapters" "$OUT_DIR/chapters-bright.png" "chapters-bright" "bright"
capture_state "intervals" "$OUT_DIR/intervals.png" "intervals" "dark"
capture_state "intervals-unavailable" "$OUT_DIR/intervals-unavailable.png" "intervals-unavailable" "dark"
SMOKE
then
  echo "Side panel smoke failed. Session log: $OUT_DIR/session.log" >&2
  cat "$OUT_DIR/session.log" >&2
  exit 1
fi

echo "Side panel smoke passed. Screenshots: $OUT_DIR/chapters-populated.png $OUT_DIR/bookmarks.png $OUT_DIR/up-next-populated.png $OUT_DIR/chapters-bright.png $OUT_DIR/intervals.png $OUT_DIR/intervals-toast.png $OUT_DIR/intervals-unavailable.png"
