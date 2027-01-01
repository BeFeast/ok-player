#!/usr/bin/env bash
# Open local media through the second-instance command line, with the pointer untouched.
# Usage: smoke-linux-song-to-film.sh PLAYER [ROUNDS [EVIDENCE_DIRECTORY]]
# The Wayland failure is covered separately by the empty GTK snapshot regression.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$(realpath "${1:?Expected the Linux player binary}")"
ROUNDS="${2:-20}"
if [[ ! "$ROUNDS" =~ ^[1-9][0-9]*$ ]] || ! [ "$ROUNDS" -gt 0 ] 2>/dev/null; then
  echo "Expected a positive round count, got: $ROUNDS" >&2
  exit 64
fi
for tool in ffmpeg xvfb-run dbus-run-session xdotool import awk timeout; do
  command -v "$tool" >/dev/null || { echo "Missing required tool: $tool" >&2; exit 127; }
done
if [[ -n "${3:-}" ]]; then
  OUT="$(realpath -m "$3")"
  mkdir "$OUT"
else
  OUT="$(mktemp -d -t okp-song-to-film.XXXXXX)"
fi
printf 'Evidence directory: %s\n' "$OUT"

for colour in red lime; do
  ffmpeg -nostdin -hide_banner -loglevel error     -f lavfi -i "color=$colour:s=320x180:r=12:d=60" -threads 1 -an -c:v ffv1 "$OUT/$colour.mkv"
done
ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i 'sine=duration=60' \
  -metadata title='Practice song' -metadata artist='Practice artist' -c:a flac "$OUT/song.flac"

if ! xvfb-run -a --server-args='-screen 0 1280x900x24 -nolisten tcp' \
  dbus-run-session -- bash -s -- "$BINARY" "$OUT" "$ROOT/scripts/smoke-wait.sh" "$ROUNDS" \
  >"$OUT/session.log" 2>&1 <<'SMOKE'
set -euo pipefail
player="$1" out="$2"
source "$3"
rounds="$4"
export GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_A11Y=none
export OKP_DISABLE_MPRIS=1 OKP_SKIP_UPDATE_CHECK=1 OKP_SKIP_OPEN_INSTALLER=1 OKP_SKIP_DEB_SELF_INSTALL=1
export OKP_DEBUG_INTERACTIONS=1
export XDG_CONFIG_HOME="$out/config" XDG_STATE_HOME="$out/state" XDG_CACHE_HOME="$out/cache"
mkdir -p "$XDG_CONFIG_HOME/ok-player"
cat >"$XDG_CONFIG_HOME/ok-player/settings.json" <<'JSON'
{
  "version": 2,
  "playback": { "auto_advance": false },
  "updates": { "auto_check": false },
  "advanced": { "mpv_conf": "ao=null\n" }
}
JSON

log="$out/app.log"
pointer="$(xdotool getmouselocation --shell | sed -n '1,2p')"
"$player" "$out/red.mkv" >"$log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true' EXIT
find_window() {
  window="$(xdotool search --all --onlyvisible --pid "$pid" --name '^OK Player$' 2>/dev/null | head -n 1)"
  [[ -n "$window" ]]
}
smoke_wait 'main window' "$pid" find_window

# The middle of each fixture is uniformly coloured. Both a scrim and lyrics change the sampled
# pixels. Alternating colours also catches a frame carried over from the previous film.
film_visible() {
  local colour="$1" sample
  sample="$(import -window "$window" -gravity center -crop 20%x20%+0+0 -format \
    '%[fx:minima.r] %[fx:maxima.r] %[fx:minima.g] %[fx:maxima.g] %[fx:maxima.b]' info:)" || return 1
  awk -v colour="$colour" '{
    exit !($5 < 0.15 &&
      ((colour == "red" && $1 > 0.80 && $4 < 0.15) ||
       (colour == "lime" && $3 > 0.80 && $2 < 0.15)))
  }' <<<"$sample"
}

missing_lyrics_since_open() {
  tail -n "+$first_line" "$log" | grep -F '"state":"missing"' >/dev/null
}

chrome_hidden() {
  [[ "$(grep -F 'interaction: chrome revealed=' "$log" | tail -n 1)" == *'revealed=false' ]]
}

smoke_wait 'first red film' "$pid" film_visible red
for ((run = 1; run <= rounds; run++)); do
  first_line=$(( $(wc -l <"$log") + 1 ))
  timeout 15 "$player" "$out/song.flac" >>"$out/opens.log" 2>&1
  smoke_wait "run $run: missing lyrics rendered" "$pid" missing_lyrics_since_open
  smoke_wait "run $run: controls hidden" "$pid" chrome_hidden
  # The trace precedes the 180 ms fade on the GTK renderer.
  sleep 0.25
  colour=lime
  if (( run % 2 == 0 )); then colour=red; fi
  timeout 15 "$player" "$out/$colour.mkv" >>"$out/opens.log" 2>&1
  within 10 smoke_wait "run $run: uncovered $colour film" "$pid" film_visible "$colour"
  [[ "$(xdotool getmouselocation --shell | sed -n '1,2p')" == "$pointer" ]]
  printf 'song_to_film %02d %s pass\n' "$run" "$colour"
done
SMOKE
then
  cat "$OUT/session.log" >&2
  exit 1
fi
cat "$OUT/session.log"
