#!/usr/bin/env bash
# Captures OK Player Linux screens headless (Xvfb, no GPU), one window per PNG.
#
#   bash docs/codex-tasks/ui-ux-audit/capture.sh OUT_DIR [SCENE...]
#   bash docs/codex-tasks/ui-ux-audit/capture.sh --list
#
# Each scene runs in its own X server, D-Bus session and empty profile, so scenes never
# overwrite each other. The binary defaults to rust/target/debug/okp-linux-gtk (set
# OKP_BIN to override; build it first with setup.sh or cargo). A failed scene is reported
# and the run continues; the exit code is the number of failed scenes.
set -uo pipefail

TASK_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$TASK_DIR/../../.." && pwd)"
BIN="${OKP_BIN:-$ROOT/rust/target/debug/okp-linux-gtk}"

PAGES="appearance playback subtitles video audio shortcuts integration updates advanced about"
all_scenes() {
  for t in light dark; do
    echo "welcome-empty-$t" "welcome-history-$t" "history-$t" "history-empty-$t" \
      "up-next-$t" "chapters-empty-$t" "media-info-$t"
    for p in $PAGES; do echo "settings-$p-$t"; done
  done | tr ' ' '\n'
}

if [[ "${1:-}" == "--list" ]]; then all_scenes; exit 0; fi
OUT="${1:?usage: capture.sh OUT_DIR [SCENE...] | --list}"; shift
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
SCENES=("$@")
if [[ ${#SCENES[@]} -eq 0 ]]; then mapfile -t SCENES < <(all_scenes); fi
[[ -x "$BIN" ]] || { echo "binary not found: $BIN (build okp-linux-gtk first)" >&2; exit 64; }
for tool in xvfb-run dbus-run-session xfwm4 xdotool xwininfo import; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool (run setup.sh)" >&2; exit 127; }
done
CROP=convert; command -v magick >/dev/null && CROP=magick

# One scene inside its own X display. Args: scene out_png window_regex theme; env set by caller.
run_scene() {
  local scene="$1" png="$2" regex="$3" work="$4"
  xvfb-run -a --server-args='-screen 0 1440x960x24 -nolisten tcp' \
    dbus-run-session -- bash -s -- "$BIN" "$png" "$regex" "$work" "$CROP" <<'SCENE'
set -uo pipefail
BIN="$1"; PNG="$2"; REGEX="$3"; WORK="$4"; CROP="$5"
xfwm4 --sm-client-disable >"$WORK/xfwm4.log" 2>&1 &
wm=$!
sleep 1
"$BIN" ${OKP_MEDIA:+"$OKP_MEDIA"} >"$WORK/app.log" 2>&1 &
app=$!
trap 'kill $app $wm 2>/dev/null' EXIT
win=""
for _ in $(seq 1 80); do
  for id in $(xdotool search --onlyvisible --name "$REGEX" 2>/dev/null); do
    w=$(xwininfo -id "$id" 2>/dev/null | awk '/Width:/ {print $2; exit}')
    [[ -n "$w" && "$w" -gt 200 ]] && { win=$id; break 2; }
  done
  sleep 0.25
done
[[ -n "$win" ]] || { echo "window /$REGEX/ did not appear" >&2; exit 1; }
xdotool windowactivate --sync "$win" >/dev/null 2>&1 || true
sleep "${OKP_SETTLE_SECONDS:-2.5}"
info=$(xwininfo -id "$win")
x=$(awk '/Absolute upper-left X:/ {print $4; exit}' <<<"$info")
y=$(awk '/Absolute upper-left Y:/ {print $4; exit}' <<<"$info")
w=$(awk '/Width:/ {print $2; exit}' <<<"$info")
h=$(awk '/Height:/ {print $2; exit}' <<<"$info")
import -window root "$WORK/root.png"
"$CROP" "$WORK/root.png" -crop "${w}x${h}+${x}+${y}" +repage "$PNG"
SCENE
}

seed_history() {
  local state="$1/xdg-state/ok-player" now
  now=$(date +%s)
  mkdir -p "$state"
  cat >"$state/history.json" <<JSON
{
  "version": 2,
  "files": {
    "/media/Films/Arrival (2016).mkv": { "position": 2710.0, "duration": 6960.0, "finished": false, "updated_at_unix": $now },
    "/media/Series/S01E02 - The Long Night.mkv": { "position": 1290.0, "duration": 3120.0, "finished": false, "updated_at_unix": $((now - 3600)) },
    "/media/Series/S01E01 - Pilot.mkv": { "position": 3100.0, "duration": 3100.0, "finished": true, "updated_at_unix": $((now - 90000)) },
    "/media/Concerts/Live at the Hall.mp4": { "position": 600.0, "duration": 5400.0, "finished": false, "updated_at_unix": $((now - 400000)) }
  }
}
JSON
}

failed=0
MEDIA="$ROOT/tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv"
for scene in "${SCENES[@]}"; do
  theme="${scene##*-}"
  name="${scene%-*}"
  work="$(mktemp -d)"
  regex='OK Player'
  # Common headless environment and an empty profile per scene.
  envs=(GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_USE_PORTAL=0 NO_AT_BRIDGE=1
        XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=XFCE
        XDG_CONFIG_HOME="$work/xdg-config" XDG_STATE_HOME="$work/xdg-state"
        XDG_CACHE_HOME="$work/xdg-cache" XDG_DATA_HOME="$work/xdg-data"
        OKP_SKIP_UPDATE_CHECK=1 OKP_DISABLE_MPRIS=1
        OKP_IDLE_THEME="$theme" OKP_SETTINGS_COLOR_SCHEME="$theme" OKP_MEDIA=)
  mkdir -p "$work/xdg-config" "$work/xdg-state" "$work/xdg-cache" "$work/xdg-data"
  case "$name" in
    welcome-empty) envs+=(OKP_WELCOME_STATE=empty) ;;
    welcome-history) seed_history "$work" ;;
    history) seed_history "$work"; envs+=(OKP_OPEN_HISTORY_ON_STARTUP=1) ;;
    history-empty) envs+=(OKP_OPEN_HISTORY_ON_STARTUP=1 OKP_HISTORY_STATE=empty) ;;
    up-next) envs+=(OKP_OPEN_SIDE_PANEL_ON_STARTUP=up-next "OKP_PLAYBACK_FRAME_PREVIEW=$theme") ;;
    chapters-empty) envs+=(OKP_OPEN_SIDE_PANEL_ON_STARTUP=chapters-empty "OKP_PLAYBACK_FRAME_PREVIEW=$theme") ;;
    media-info) envs+=(OKP_OPEN_MEDIA_INFO_ON_STARTUP=1 "OKP_MEDIA=$MEDIA"); regex='^Media' ;;
    settings-*)
      envs+=(OKP_OPEN_SETTINGS_ON_STARTUP=1 "OKP_OPEN_SETTINGS_PAGE_ON_STARTUP=${name#settings-}")
      regex='^Settings$' ;;
    *) echo "unknown scene: $scene (see --list)" >&2; failed=$((failed + 1)); rm -rf "$work"; continue ;;
  esac
  if [[ "$theme" != light && "$theme" != dark ]]; then
    echo "scene must end in -light or -dark: $scene" >&2; failed=$((failed + 1)); rm -rf "$work"; continue
  fi
  if env "${envs[@]}" timeout 60s bash -c "$(declare -f run_scene); BIN='$BIN' CROP='$CROP' run_scene '$scene' '$OUT/$scene.png' '$regex' '$work'" \
      >"$work/scene.log" 2>&1 && [[ -s "$OUT/$scene.png" ]]; then
    echo "ok     $scene -> $OUT/$scene.png"
  else
    failed=$((failed + 1))
    echo "FAILED $scene (log below)"
    sed 's/^/    /' "$work/scene.log" | tail -n 15
    tail -n 15 "$work/app.log" 2>/dev/null | sed 's/^/    app: /'
  fi
  rm -rf "$work"
done
exit "$failed"
