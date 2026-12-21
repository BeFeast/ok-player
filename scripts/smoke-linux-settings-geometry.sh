#!/usr/bin/env bash
# X11/Xvfb regression for the Settings window geometry on small and ordinary screens (#719).
#
# For each screen the window is opened on About (taller than a small work area) and on
# Advanced (shorter than the 560 px pre-content guess), and the Settings geometry record is
# checked against the screen:
#   - the window fits the screen and its work area;
#   - the record's `work-area-h` is the work area of the monitor the window is on;
#   - a first page shorter than the opening guess is not held at the guess (#719 item 3).
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
ISOLATED_XVFB="$ROOT/scripts/run-linux-isolated-xvfb-session.sh"
ISOLATED_DBUS="$ROOT/scripts/run-linux-isolated-dbus-session.sh"
SCREENS=(${OKP_SETTINGS_GEOMETRY_SCREENS:-640x480 1280x720 1920x1080})
PAGES=(about advanced)
# Monitor height less the panel/dock margin every companion window keeps uncovered.
WORK_AREA_MARGIN=48
OPENING_GUESS=560

if [[ "${1:-}" == "--inner" ]]; then
  shift
  BINARY="${1:?missing binary}"
  OUT_DIR="${2:?missing output directory}"
  SCREEN="${3:?missing screen}"
  PAGE="${4:?missing page}"
  screen_w="${SCREEN%x*}"
  screen_h="${SCREEN#*x}"

  export GDK_BACKEND=x11
  export GTK_USE_PORTAL=0
  export NO_AT_BRIDGE=1
  export XDG_SESSION_TYPE=x11
  export XDG_CURRENT_DESKTOP=XFCE
  export XDG_STATE_HOME="$OUT_DIR/state"
  export XDG_CONFIG_HOME="$OUT_DIR/config"
  export XDG_CACHE_HOME="$OUT_DIR/cache"
  export LIBGL_ALWAYS_SOFTWARE=1
  mkdir -p "$XDG_STATE_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME"

  xfwm4 --sm-client-disable >"$OUT_DIR/xfwm4.log" 2>&1 &
  wm_pid=$!
  app_pid=""
  cleanup() {
    [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null || true
    kill "$wm_pid" 2>/dev/null || true
  }
  trap cleanup EXIT
  for _ in $(seq 1 100); do
    xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' && break
    sleep 0.05
  done
  xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id' || {
    echo "xfwm4 did not become ready" >&2
    exit 75
  }

  field() {
    awk -v key="$1" '
      index($0, "interaction: settings-geometry part=window ") == 1 {
        for (i = 1; i <= NF; i++) { split($i, pair, "="); if (pair[1] == key) { value = pair[2] } }
      }
      END { if (value == "") { print "" } else if (value ~ /^[0-9.-]+$/) { printf "%.0f\n", value } else { print value } }
    ' "$OUT_DIR/app.log"
  }

  OKP_DEBUG_INTERACTIONS=1 \
  OKP_OPEN_SETTINGS_ON_STARTUP=1 \
  OKP_OPEN_SETTINGS_PAGE_ON_STARTUP="$PAGE" \
  OKP_SETTINGS_COLOR_SCHEME=light \
  OKP_DISABLE_MPRIS=1 \
  OKP_SKIP_UPDATE_CHECK=1 \
  OKP_SKIP_OPEN_INSTALLER=1 \
  OKP_SKIP_DEB_SELF_INSTALL=1 \
  timeout 120s "$BINARY" >"$OUT_DIR/app.log" 2>&1 &
  app_pid=$!

  # The record publishes only on change: a sequence that stops advancing is the layout settling.
  last="" stable=0 settled=0
  for _ in $(seq 1 320); do
    current="$(field seq)"
    if [[ -n "$current" && "$current" == "$last" ]]; then
      stable=$((stable + 1))
      (( stable >= 8 )) && { settled=1; break; }
    else
      stable=0
    fi
    last="$current"
    sleep 0.25
  done
  (( settled )) || {
    echo "$SCREEN $PAGE: the Settings layout never settled" >&2
    cat "$OUT_DIR/app.log" >&2
    exit 1
  }

  page="$(field page)" w="$(field w)" h="$(field h)"
  work_area_h="$(field work-area-h)" overflow="$(field overflow)"
  fail() {
    echo "$SCREEN $PAGE: $* (window ${w}x${h}, work-area-h=${work_area_h}, overflow=${overflow})" >&2
    exit 1
  }
  [[ "$page" == "$PAGE" ]] || fail "settled on '$page'"
  expected_work_area=$(( screen_h - WORK_AREA_MARGIN ))
  (( work_area_h == expected_work_area )) \
    || fail "the record reports a ${work_area_h}px work area on a ${screen_h}px monitor"
  (( w <= screen_w )) || fail "the window is wider than the ${screen_w}px screen"
  (( h <= work_area_h )) || fail "the window is taller than its work area"
  if (( overflow > 0 )); then
    (( h == work_area_h )) || fail "the page scrolls inside a window that could still grow"
  fi
  if [[ "$PAGE" == "advanced" ]] && (( expected_work_area > OPENING_GUESS )); then
    (( overflow == 0 )) || fail "a page shorter than the work area opened scrolled"
    (( h < OPENING_GUESS )) || fail "a short first page was held at the ${OPENING_GUESS}px opening guess"
  fi

  kill "$app_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  app_pid=""
  if awk '/panicked at|fatal runtime error|Aborted|core dumped/ { found = 1 } END { exit !found }' \
      "$OUT_DIR/app.log"; then
    fail "fatal process diagnostic in the app log"
  fi
  printf '%s\n' "screen=$SCREEN page=$PAGE window=${w}x${h} work_area_h=$work_area_h overflow=$overflow status=pass" \
    | tee -a "$OUT_DIR/results.txt"
  exit 0
fi

BINARY="${1:-$ROOT/rust/target/debug/okp-linux-gtk}"
OUT_DIR="${2:-$ROOT/artifacts/manual-ui/linux-settings-geometry-smoke}"
for tool in xfwm4 xprop awk timeout; do
  command -v "$tool" >/dev/null 2>&1 || { echo "Missing required tool: $tool" >&2; exit 127; }
done
[[ -x "$BINARY" ]] || { echo "Missing executable: $BINARY" >&2; exit 127; }

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"
for screen in "${SCREENS[@]}"; do
  for page in "${PAGES[@]}"; do
    run_dir="$OUT_DIR/$screen-$page"
    mkdir -p "$run_dir"
    __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
      "$ISOLATED_XVFB" \
      "$run_dir/xvfb-evidence.txt" \
      "$run_dir/xvfb.log" \
      "-screen 0 ${screen}x24 -nolisten tcp" \
      "$ISOLATED_DBUS" \
      "$run_dir/dbus-evidence.txt" \
      "$0" --inner "$BINARY" "$run_dir" "$screen" "$page"
  done
done
echo "Settings geometry smoke passed. Results: $OUT_DIR/*/results.txt"
