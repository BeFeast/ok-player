#!/usr/bin/env bash
# Captures OK Player Linux screens headless (Xvfb, no GPU), one window per PNG.
#
#   bash docs/codex-tasks/ui-ux-audit/capture.sh OUT_DIR [SCENE...]
#   bash docs/codex-tasks/ui-ux-audit/capture.sh --list
#
# For faster full runs set OKP_CAPTURE_JOBS to a small positive integer (default 1).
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
    for extra in welcome-narrow welcome-floor welcome-posters history-private history-cleared \
      history-error history-loading history-no-match history-narrow history-contrast \
      chapters bookmarks intervals intervals-unavailable up-next-empty \
      lyrics-synced lyrics-plain lyrics-empty media-stats media-missing media-long \
      settings-contrast update-banner update-checking update-available update-error \
      update-install-error update-skipped update-up-to-date open-url subtitle-search subtitle-results \
      seek-preview seek-thumbnail toast toast-action osd player player-floor player-narrow \
      compact compact-floor subtitle-selected subtitle-empty subtitle-searchable \
      audio-selected audio-empty speed command command-search command-empty context \
      volume-normal volume-muted volume-boost playback-error; do echo "$extra-$t"; done
    for p in $PAGES; do echo "settings-$p-$t"; done
  done | tr ' ' '\n'
}

if [[ "${1:-}" == "--list" ]]; then all_scenes; exit 0; fi
OUT="${1:?usage: capture.sh OUT_DIR [SCENE...] | --list}"; shift
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
SCENES=("$@")
if [[ ${#SCENES[@]} -eq 0 ]]; then
  mapfile -t SCENES < <(all_scenes)
  jobs=${OKP_CAPTURE_JOBS:-1}
  if [[ $jobs =~ ^[1-9][0-9]*$ ]] && (( jobs > 1 )); then
    # Keep each PID until collected, even if several workers exit between waits.
    workers=()
    failed=0
    for scene in "${SCENES[@]}"; do
      bash "$TASK_DIR/capture.sh" "$OUT" "$scene" &
      workers+=("$!")
      if (( ${#workers[@]} >= jobs )); then
        wait "${workers[0]}" || ((failed+=1))
        workers=("${workers[@]:1}")
      fi
    done
    for pid in "${workers[@]}"; do
      wait "$pid" || ((failed+=1))
    done
    exit "$failed"
  fi
fi
[[ -x "$BIN" ]] || { echo "binary not found: $BIN (build okp-linux-gtk first)" >&2; exit 64; }
for tool in flock xvfb-run dbus-run-session xfwm4 xdotool xwininfo import python3 ffmpeg; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool (run setup.sh)" >&2; exit 127; }
done
CROP=convert; command -v magick >/dev/null && CROP=magick

# One scene per X display. Args: out_png window_regex work_dir.
run_scene() {
  local png="$1" regex="$2" work="$3"
  # Serialize display selection through Xvfb readiness. The capture itself runs
  # in parallel. Each worker opens its own descriptor on the same runner file.
  flock -x 9 || return 1
  xvfb-run -a --server-args='-screen 0 1440x960x24 -nolisten tcp' \
    bash -c 'flock -u 9 || exit 1; exec "$@" 9<&-' bash \
    dbus-run-session -- bash -s -- "$BIN" "$png" "$regex" "$work" "$CROP" <<'SCENE'
set -euo pipefail
BIN="$1"; PNG="$2"; REGEX="$3"; WORK="$4"; CROP="$5"
xdotool mousemove 1 1
xfwm4 --sm-client-disable --compositor=off >"$WORK/xfwm4.log" 2>&1 &
wm=$!
sleep 1
"$BIN" ${OKP_MEDIA:+"$OKP_MEDIA"} >"$WORK/app.log" 2>&1 &
app=$!
trap 'kill "$app" "$wm" 2>/dev/null || true; wait "$app" "$wm" 2>/dev/null || true' EXIT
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
case $SCENE in
  open-url)
    xdotool windowfocus "$win" key u
    win=$(timeout 6 xdotool search --sync --onlyvisible --name '^Open URL$' | tail -1) ;;
  subtitle-results) xdotool type --clearmodifiers matching; xdotool key Return ;;
  welcome-narrow|history-narrow) xdotool windowsize "$win" 480 540 ;;
  welcome-floor|player-floor) xdotool windowsize "$win" 320 180 mousemove --window "$win" 160 90 ;;
  player-narrow) xdotool windowsize "$win" 480 270 mousemove --window "$win" 220 120 ;;
  compact*) xdotool mousemove --window "$win" 140 80 ;;
  seek-thumbnail)
    # Locate the interactive rail from the app's geometry, as in smoke-linux-seek-preview.sh.
    xdotool mousemove --window "$win" 400 400
    for attempt in {1..30}; do
      point=$(awk '/geometry part=osc-timeline-0 .*interactive=1/ {
          for (i=1;i<=NF;i++) {split($i,a,"="); f[a[1]]=a[2]}
          x=int(f["local-x"]+f["w"]/2); y=int(f["local-y"]+f["h"]/2)
        } END {if (x>0 && y>0) print x,y}' "$WORK/app.log")
      if [[ -n $point ]]; then
        read -r sx sy <<<"$point"
        xdotool mousemove --window "$win" "$((sx+attempt%3))" "$sy"
      fi
      if grep -Fq 'seek-hover=shown' "$WORK/app.log"; then break; fi
      sleep .15
    done
    sleep 2
    grep -Fq 'seek-thumbnail=shown' "$WORK/app.log" || { echo 'seek thumbnail not shown' >&2; exit 1; } ;;
  player|speed|audio-*|subtitle-selected|subtitle-empty|subtitle-searchable|command*|context)
    xdotool windowfocus "$win" key space mousemove --window "$win" 560 340
    sleep .5
    # Same 1120 x 680 preview and anchors as smoke-linux-track-popovers.sh.
    case $SCENE in
      player) ;;
      speed) xdotool mousemove --window "$win" 749 630 click 1 ;;
      audio-*) xdotool mousemove --window "$win" 874 630 click 1 ;;
      subtitle-*) xdotool mousemove --window "$win" 822 630 click 1 ;;
      command*) xdotool mousemove --window "$win" 1072 630 click 1 ;;
      context) xdotool click 3 ;;
    esac
    if [[ $SCENE != player ]]; then
      sleep 1.2
      # Popovers extend outside their parent. Exclude GTK's transparent shadow.
      popup=$(xwininfo -root -tree | awk '/^     0x.*"okp-linux-gtk"/ {
          split($5,a,/[x+]/)
          if (a[1]<600 && a[2]>96 && a[1]*a[2]>area) {area=a[1]*a[2]; win=$1}
        } END {print win}')
      [[ -n $popup ]] || { echo 'popover not found' >&2; exit 1; }
      import -window "$popup" "$WORK/popup.png"
      read -r w h < <("$CROP" "$WORK/popup.png" -format '%w %h\n' info:)
      "$CROP" "$WORK/popup.png" -crop "$((w-96))x$((h-96))+48+36" +repage -strip -depth 8 -quality 95 "$PNG"
      colours=$("$CROP" "$PNG" -format '%k' info:)
      (( colours > 1 )) || { echo 'blank popup' >&2; exit 1; }
      exit 0
    fi ;;
esac
sleep .5
info=$(xwininfo -id "$win")
x=$(awk '/Absolute upper-left X:/ {print $4; exit}' <<<"$info")
y=$(awk '/Absolute upper-left Y:/ {print $4; exit}' <<<"$info")
w=$(awk '/Width:/ {print $2; exit}' <<<"$info")
h=$(awk '/Height:/ {print $2; exit}' <<<"$info")
import -window root "$WORK/root.png"
"$CROP" "$WORK/root.png" -crop "${w}x${h}+${x}+${y}" +repage -strip -depth 8 -quality 95 "$PNG"
SCENE
}

seed_history() {
  local state="$1/xdg-state/ok-player" now
  now=$(date +%s)
  # The shelf hides missing local files. Use existing synthetic items under the profile.
  mkdir -p "$state" "$1/Collection/Films" "$1/Collection/Series" "$1/Collection/Concerts"
  touch "$1/Collection/Films/Arrival (2016).mkv" "$1/Collection/Series/S01E02 - The Long Night.mkv" \
        "$1/Collection/Series/S01E01 - Pilot.mkv" "$1/Collection/Concerts/Live at the Hall.mp4"
  cat >"$state/history.json" <<JSON
{
  "version": 2,
  "files": {
    "$1/Collection/Films/Arrival (2016).mkv": { "position": 2710.0, "duration": 6960.0, "finished": false, "updated_at_unix": $now },
    "$1/Collection/Series/S01E02 - The Long Night.mkv": { "position": 1290.0, "duration": 3120.0, "finished": false, "updated_at_unix": $((now - 3600)) },
    "$1/Collection/Series/S01E01 - Pilot.mkv": { "position": 3100.0, "duration": 3100.0, "finished": true, "updated_at_unix": $((now - 90000)) },
    "$1/Collection/Concerts/Live at the Hall.mp4": { "position": 600.0, "duration": 5400.0, "finished": false, "updated_at_unix": $((now - 400000)) }
  }
}
JSON
}

export -f run_scene
failed=0
for scene in "${SCENES[@]}"; do
  theme="${scene##*-}"
  name="${scene%-*}"
  if ! all_scenes | grep -Fx -- "$scene" >/dev/null; then
    echo "unknown scene: $scene (see --list)" >&2
    failed=$((failed + 1))
    continue
  fi
  work="$(mktemp -d)" || exit 1
  regex='OK Player'
  frame=dark
  if [[ $theme == light ]]; then frame=bright; fi
  # Common headless environment and an empty profile per scene.
  envs=(GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_USE_PORTAL=0 NO_AT_BRIDGE=1
        SCENE="$name" HOME="$work" XDG_RUNTIME_DIR="$work" GTK_A11Y=none
        OKP_GTK_THEME_PREVIEW="$theme" OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
        XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=XFCE
        XDG_CONFIG_HOME="$work/xdg-config" XDG_STATE_HOME="$work/xdg-state"
        XDG_CACHE_HOME="$work/xdg-cache" XDG_DATA_HOME="$work/xdg-data"
        OKP_SKIP_UPDATE_CHECK=1 OKP_DISABLE_MPRIS=1
        OKP_IDLE_THEME="$theme" OKP_SETTINGS_COLOR_SCHEME="$theme" OKP_MEDIA=)
  mkdir -p "$work/xdg-config" "$work/xdg-state" "$work/xdg-cache" "$work/xdg-data"
  case "$name" in
    welcome-empty) envs+=(OKP_WELCOME_STATE=empty) ;;
    welcome-history|welcome-narrow|welcome-floor) seed_history "$work" ;;
    welcome-posters)
      if ! python3 "$ROOT/scripts/make-linux-recents-fixture.py" "$work"; then
        echo "FAILED $scene (poster fixture)"; failed=$((failed+1)); rm -rf "$work"; continue
      fi
      envs+=(XDG_STATE_HOME="$work/state" OKP_POSTER_FIXTURE_DIR="$work/posters") ;;
    history|history-*)
      seed_history "$work"
      envs+=(OKP_OPEN_HISTORY_ON_STARTUP=1)
      case $name in
        history-private) envs+=(OKP_PRIVATE_SESSION_ON_STARTUP=1) ;;
        history-contrast) envs+=(GTK_THEME=HighContrast) ;;
        history|history-narrow) ;;
        *) envs+=(OKP_HISTORY_STATE="${name#history-}") ;;
      esac ;;
    chapters*|up-next*|bookmarks|intervals*)
      envs+=(OKP_OPEN_SIDE_PANEL_ON_STARTUP="$name" OKP_SIDE_PANEL_PREVIEW_SUBSTRATE="$frame") ;;
    lyrics-*) envs+=(OKP_OPEN_LYRICS_ON_STARTUP="${name#lyrics-}") ;;
    media-*)
      envs+=(OKP_OPEN_MEDIA_INFO_ON_STARTUP=1 OKP_MEDIA_INFO_PREVIEW="${name#media-}")
      if [[ $name == media-stats ]]; then envs+=(OKP_MEDIA_INFO_TAB=stats); fi
      regex='^Media Information$' ;;
    open-url) ;;
    subtitle-search|subtitle-results)
      envs+=(OKP_OPEN_SUBTITLE_SEARCH_ON_STARTUP=1); regex='^Search Subtitles$' ;;
    seek-preview) envs+=(OKP_OPEN_SEEK_PREVIEW_ON_STARTUP=1) ;;
    toast) envs+=(OKP_STATUS_TOAST_MESSAGE_PREVIEW="Screenshot saved" OKP_SETTLE_SECONDS=1.6) ;;
    toast-action) envs+=(OKP_SAVED_SCREENSHOT_TOAST_PREVIEW="Blue Hour.png") ;;
    osd) envs+=(OKP_OSD_PREVIEW_ON_STARTUP=1 OKP_SETTLE_SECONDS=.6) ;;
    playback-error) touch "$work/Broken.mkv"; envs+=(OKP_MEDIA="$work/Broken.mkv") ;;
    player*|compact*|subtitle-*|audio-*|speed|command*|context|volume-*|seek-thumbnail)
      # Keep the preview loaded through hover and popup checks, without external files.
      if ! ffmpeg -loglevel error -f lavfi -i 'testsrc2=size=640x360:rate=24:duration=24' \
          -c:v libx264 -threads 1 -preset ultrafast -g 24 -an "$work/Blue Hour.mkv"; then
        echo "FAILED $scene (video fixture)"; failed=$((failed+1)); rm -rf "$work"; continue
      fi
      envs+=(OKP_MEDIA="$work/Blue Hour.mkv" OKP_FIXED_VIEWPORT_SMOKE=1 OKP_PLAYBACK_FRAME_PREVIEW="$frame")
      case $name in
        player-floor|player-narrow) envs+=(OKP_NARROW_COMMAND_PREVIEW=1) ;;
        compact-floor) envs+=(OKP_START_COMPACT=1 OKP_COMPACT_START_AT_FLOOR=1) ;;
        compact) envs+=(OKP_START_COMPACT=1) ;;
        volume-*) envs+=(OKP_VOLUME_PREVIEW="${name#volume-}") ;;
        audio-*|subtitle-*) envs+=(OKP_PLAYER_POPOVER_PREVIEW_STATE="$name") ;;
        command-search) envs+=(OKP_COMMAND_SEARCH_QUERY=window) ;;
        command-empty) envs+=(OKP_COMMAND_SEARCH_QUERY=zzznomatch) ;;
        seek-thumbnail) envs+=(OKP_DEBUG_INTERACTIONS=1) ;;
      esac ;;
    update-banner) envs+=(OKP_SETTINGS_UPDATE_PREVIEW=available) ;;
    update-*)
      envs+=(OKP_OPEN_SETTINGS_ON_STARTUP=1 OKP_OPEN_SETTINGS_PAGE_ON_STARTUP=updates
             OKP_SETTINGS_UPDATE_PREVIEW="${name#update-}"); regex='^Settings$' ;;
    settings-contrast)
      envs+=(GTK_THEME=HighContrast OKP_OPEN_SETTINGS_ON_STARTUP=1 OKP_OPEN_SETTINGS_PAGE_ON_STARTUP=playback)
      regex='^Settings$' ;;
    settings-*)
      envs+=(OKP_OPEN_SETTINGS_ON_STARTUP=1 "OKP_OPEN_SETTINGS_PAGE_ON_STARTUP=${name#settings-}")
      regex='^Settings$' ;;
    *) echo "unknown scene: $scene (see --list)" >&2; failed=$((failed + 1)); rm -rf "$work"; continue ;;
  esac
  if env "${envs[@]}" BIN="$BIN" CROP="$CROP" timeout 60s bash -c 'run_scene "$@"' \
      bash "$OUT/$scene.png" "$regex" "$work" \
      9<"$TASK_DIR/capture.sh" >"$work/scene.log" 2>&1 && [[ -s "$OUT/$scene.png" ]]; then
    echo "ok     $scene -> $OUT/$scene.png"
  else
    failed=$((failed + 1))
    echo "FAILED $scene (log below)"
    sed 's/^/    /' "$work/scene.log" | tail -n 15
    tail -n 15 "$work/app.log" 2>/dev/null | sed 's/^/    app: /'
  fi
  # A session service can still be writing its final cache as the bus exits.
  rm -rf "$work" 2>/dev/null || { sleep .3; rm -rf "$work"; }
done
exit "$failed"
