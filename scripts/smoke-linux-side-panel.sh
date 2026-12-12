#!/usr/bin/env bash
# Canonical Chapters / Up Next visual guard. Captures the established states plus
# the metadata-less interval fallback and its Detect chapters outcome. Measure
# the rendered panel, including both themes and the controls inside it.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export OKP_OSC_TARGET_HELPER="$ROOT/scripts/linux-osc-target.sh"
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
source "$OKP_OSC_TARGET_HELPER"

BINARY="$1"
OUT_DIR="$2"

export OKP_FIXED_VIEWPORT_SMOKE=1
export GDK_BACKEND=x11
export GSK_RENDERER=cairo
export OKP_SKIP_UPDATE_CHECK=1
export GTK_USE_PORTAL=0
export NO_AT_BRIDGE=1
export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP=XFCE

xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
wm_pid=$!

kill_app() {
  [[ -n "${app_pid:-}" ]] && kill "$app_pid" 2>/dev/null || true
}
trap 'kill_app; kill "$wm_pid" 2>/dev/null || true' EXIT

sleep 1

capture_state() {
  local fixture="$1" shot="$2" label="$3" substrate="$4"
  rm -f "$OUT_DIR/app.log" "$OUT_DIR/window.ids"
  OKP_GTK_THEME_PREVIEW="$([[ "$substrate" == bright ]] && echo light || echo dark)" \
  OKP_OPEN_SIDE_PANEL_ON_STARTUP="$fixture" \
  OKP_SIDE_PANEL_PREVIEW_SUBSTRATE="$substrate" \
  OKP_DEBUG_INTERACTIONS=1 \
  OKP_SKIP_OPEN_INSTALLER=1 \
  OKP_SKIP_DEB_SELF_INSTALL=1 \
  timeout 12s "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
  app_pid=$!

  sleep 5
  xdotool search --name "OK Player" >"$OUT_DIR/window.ids" || true
  window_id="$(head -n1 "$OUT_DIR/window.ids" || true)"
  if [[ -z "$window_id" ]]; then
    echo "$label: main window did not appear" >&2
    cat "$OUT_DIR/app.log" >&2 || true
    exit 1
  fi

  xwininfo -id "$window_id" >"$OUT_DIR/${label}.xwininfo"
  width="$(awk '/Width:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  height="$(awk '/Height:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  border="$(awk '/Border width:/ { print $3; exit }' "$OUT_DIR/${label}.xwininfo")"
  state="$(awk -F': ' '/Map State:/ { print $2; exit }' "$OUT_DIR/${label}.xwininfo")"
  if [[ "$width" != "1120" || "$height" != "680" || "$border" != "0" || "$state" != "IsViewable" ]]; then
    echo "$label: unexpected main window geometry: ${width}x${height}, border=${border}, state=${state}" >&2
    exit 1
  fi

  import -window "$window_id" "$shot"

  read -r panel_x panel_y panel_w panel_h < <(player_geometry "$OUT_DIR/app.log" side-panel)
  if (( panel_x < 0 || panel_y < 42 || panel_w < 316 || panel_w > 380 ||
        panel_x + panel_w > width || panel_h < 300 || panel_y + panel_h > height - 80 )); then
    echo "$label: panel outside its safe area: $panel_x $panel_y $panel_w $panel_h" >&2
    exit 1
  fi
  for target in panel-tab-0 panel-tab-1 panel-close-0; do
    read -r x y w h < <(player_geometry "$OUT_DIR/app.log" "$target")
    if (( x < panel_x || y < panel_y || x + w > panel_x + panel_w ||
          y + h > panel_y + panel_h || w < 24 || h < 24 )); then
      echo "$label: unreachable $target at $x $y $w $h" >&2
      exit 1
    fi
  done
  # The screenshot is the visual baseline. Exercise the controls the
  # session has actually mapped, independently of the user's GTK palette.
  case "$fixture" in
    chapters) player_geometry "$OUT_DIR/app.log" chapter-row-0 >/dev/null ;;
    up-next) player_geometry "$OUT_DIR/app.log" queue-menu-0 >/dev/null ;;
  esac

  if [[ "$fixture" == "intervals" ]]; then
    # The Detect chapters row is deliberately kept at the initial scroll position.
    # Activate it and require the no-engine build to report an honest unavailable
    # state instead of starting fake progress or blocking playback.
    read -r x y < <(player_geometry "$OUT_DIR/app.log" panel-detect-0 0.5)
    xdotool mousemove --window "$window_id" "$x" "$y" click 1
    sleep 1
    if ! rg -q '^interaction: chapter-detection=unavailable$' "$OUT_DIR/app.log"; then
      echo "$label: Detect chapters did not resolve to the honest unavailable state" >&2
      cat "$OUT_DIR/app.log" >&2 || true
      exit 1
    fi
    import -window "$window_id" "$OUT_DIR/intervals-toast.png"
  fi

  read -r x y < <(player_geometry "$OUT_DIR/app.log" panel-close-0 0.5)
  xdotool mousemove --window "$window_id" "$x" "$y" click 1
  sleep 0.5
  # GtkRevealer keeps its allocation after its controls are unmapped.
  if ! kill -0 "$app_pid" || player_geometry "$OUT_DIR/app.log" panel-close-0 >/dev/null 2>&1; then
    echo "$label: the panel did not close cleanly" >&2
    exit 1
  fi
  echo "$label: panel=${panel_x},${panel_y} ${panel_w}x${panel_h} close=pass"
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
