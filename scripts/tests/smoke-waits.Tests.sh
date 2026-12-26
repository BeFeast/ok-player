#!/usr/bin/env bash
# The waits of the smoke checks: they last as long as it takes, and an event that never comes is a
# failure that says what it was.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT
# shellcheck source=scripts/smoke-wait.sh
source "$ROOT/scripts/smoke-wait.sh"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# It comes late, but it comes.
looks=0
on_the_fifth_look() { ((++looks >= 5)); }
smoke_wait "the fifth look" "" on_the_fifth_look || fail "it gave up"
((looks == 5)) || fail "it looked $looks times"

# It never comes.
if OKP_SMOKE_LIMIT=1 smoke_wait "the moon" "" false 2>"$TEST_ROOT/said"; then fail "nothing came"; fi
grep -q 'waited 1 s, and this never came: the moon' "$TEST_ROOT/said" || fail "it does not say what"

# After an action of the viewer the limit is short, and never longer than the one of the test.
if within 1 smoke_wait "the sun" "" false 2>"$TEST_ROOT/said"; then fail "nothing came"; fi
grep -q 'waited 1 s, and this never came: the sun' "$TEST_ROOT/said" || fail "the short limit is not kept"
if OKP_SMOKE_LIMIT=1 within 60 smoke_wait "the sea" "" false 2>"$TEST_ROOT/said"; then fail "nothing came"; fi
grep -q 'waited 1 s, and this never came: the sea' "$TEST_ROOT/said" || fail "the shorter limit is not kept"

# The process has ended, and nobody waits for the limit.
sleep 0 &
ended=$!
wait "$ended"
if smoke_wait "a word of it" "$ended" false 2>"$TEST_ROOT/said"; then fail "it is gone"; fi
grep -q 'the process ended before this came: a word of it' "$TEST_ROOT/said" || fail "no reason"

# The checks themselves, with a player that starts, says nothing and shows no window.
silent="$TEST_ROOT/player"
# A check may give the player a PATH of its own.
printf '#!/bin/sh\nexec %s 600\n' "$(type -P sleep)" >"$silent"
chmod +x "$silent"
wrong=0
# A check reads nothing: ffmpeg in it would take the rest of the list.
while IFS='|' read -r check reason; do
  if OKP_SMOKE_LIMIT=2 "$ROOT/scripts/$check" "$silent" "$TEST_ROOT/$check" \
    </dev/null >"$TEST_ROOT/$check.out" 2>&1; then
    echo "$check passes with a player that does nothing" >&2
    wrong=1
    continue
  fi
  grep -qF "$reason" "$TEST_ROOT/$check.out" || {
    tail -20 "$TEST_ROOT/$check.out" >&2
    echo "$check does not say: $reason" >&2
    wrong=1
  }
done <<'CHECKS'
smoke-linux-lyrics-session.sh|this never came: Synced: three lines in a row, each with its sound
smoke-linux-lyrics-lookup.sh|this never came: echo-lookup.log: interaction: lyrics-view=
smoke-linux-open-url-session.sh|this never came: missing: the player's window
smoke-linux-media-info-session.sh|this never came: the film is loaded
smoke-linux-screenshots-session.sh|this never came: the film is loaded
smoke-linux-ab-loop-session.sh|this never came: playlist-smoke: file-loaded loop
smoke-linux-save-m3u-session.sh|this never came: playlist-smoke: file-loaded Clip 1.mp4
smoke-linux-clip-export-session.sh|this never came: interaction: clip-export-dialog=open
smoke-linux-save-video-session.sh|this never came: interaction: save-video-stage=Downloading video
CHECKS
# A player that answers, and too late: the checks that prove a quick answer have to see it. The
# player and the desktop are stand-ins that say everything these checks wait for; only the word after
# the action comes $LATE seconds after the last thing the check did to the window. What the checks
# look at after that does not matter here.
desk="$TEST_ROOT/desk"
mkdir "$desk"
printf '#!/bin/sh\n[ "$1" = search ] && { echo 4194310; exit; }\n: >"$TOUCHED"\n' >"$desk/xdotool"
printf '#!/bin/sh\nexec %s 600\n' "$(type -P sleep)" >"$desk/xfwm4"
printf '#!/bin/sh\nfor last; do :; done\n: >"$last"\n' >"$desk/import"
printf '#!/bin/sh\necho "  Width: 1280"\n' >"$desk/xwininfo"
cat >"$desk/player" <<'PLAYER'
#!/usr/bin/env bash
say() { printf 'interaction: %s\n' "$@"; }
late_word() {
  until [[ -e "$TOUCHED" ]] && (($(date +%s) - $(stat -c %Y "$TOUCHED") >= LATE)); do sleep 0.2; done
}
case "$1" in
  *seek-preview.mp4)
    echo 'playlist-smoke: file-loaded seek-preview.mp4'
    say 'geometry part=osc-timeline-0 local-x=10.0 local-y=700.0 w=900.0 h=20.0 interactive=1' \
      'chrome revealed=true' seek-hover=shown seek-thumbnail=shown
    late_word
    say 'chrome revealed=false'
    if [[ -n "${COMES_BACK:-}" ]]; then sleep 1; say 'chrome revealed=true' 'chrome revealed=false'; fi ;;
  *'Clip Source.mkv')
    say clip-export-dialog=open \
      'clip-export-view={"source_eligible":true,"ffmpeg_available":true,"range_ready":true}'
    if [[ "$OKP_CLIP_EXPORT_DESTINATION_DIR" == */cancel-exports ]]; then
      say 'clip-export-view={"evaluated_end_seconds":20.0}' 'clip-export-action=start result="started"' \
        'clip-export-view={"state":"running"}' 'clip-export-action=cancel result="cancelling"'
      late_word
      say 'clip-export-view={"state":"cancelled"}' 'clip-export-notice=Clip export canceled'
    fi ;;
  *.flac)
    say 'lyrics-view={"state":"missing","can_lookup_online":true}' 'lyrics-action-button=Look up online' \
      'geometry part=lyrics-action-0 local-x=1.0 local-y=1.0 w=9.0 h=9.0' lyrics-action=lookup \
      'lyrics-view={"state":"synced","origin":"lrclib_exact"}' \
      'lyrics-view={"state":"synced","origin":"cache"}' \
      'lyrics-view={"state":"not_found","message":"No lyrics found on LRCLIB"}' \
      'lyrics-action-button=Try again' 'lyrics-view={"state":"loading","lookup_in_flight":true}' \
      lyrics-action-button=Cancel lyrics-action=cancel
    (for line in 0 1 2; do say lyrics-active=$line; sleep 2.5; done) &
    if [[ "$1" == */Slow.flac ]]; then
      server="$(sed -n 's/.*"lrclib_base_url": "\([^"]*\)".*/\1/p' "$XDG_CONFIG_HOME/ok-player/settings.json")"
      python3 -c 'import sys, urllib.request; urllib.request.urlopen(sys.argv[1])' \
        "$server/api/get?track_name=Slow+Signal" >/dev/null 2>&1 &
    fi
    late_word
    say 'lyrics-view={"state":"missing","message":"Lyrics lookup cancelled"}' ;;
esac
exec sleep 600
PLAYER
chmod +x "$desk"/*

# late CHECK SECONDS: the output of the check with a player that takes so long.
late() {
  PATH="$desk:$PATH" LATE="$2" TOUCHED="$TEST_ROOT/touched-$1-$2" "$ROOT/scripts/smoke-linux-$1.sh" "$desk/player" "$TEST_ROOT/late-$1-$2" \
    </dev/null >"$TEST_ROOT/late-$1-$2.out" 2>&1 || true
}
# A quick answer has to pass this place, or the check would be red for another reason.
answers='seek-preview|3|12|The controls stayed up under a resting pointer
clip-export-session|1|40|cancel: the export never reported canceled
lyrics-lookup|1|11|Slow Signal: Cancel did not return to the cancelled state'
while IFS='|' read -r check quick slow _; do
  late "$check" "$quick" &
  late "$check" "$slow" &
done <<<"$answers"
COMES_BACK=1 late seek-preview 2 &
wait
grep -qF 'The controls came back under a resting pointer' "$TEST_ROOT/late-seek-preview-2.out" || {
  tail -20 "$TEST_ROOT/late-seek-preview-2.out" >&2
  echo "seek-preview passes controls that come back" >&2
  wrong=1
}
while IFS='|' read -r check quick slow reason; do
  if ! grep -qF "$reason" "$TEST_ROOT/late-$check-$slow.out"; then
    tail -20 "$TEST_ROOT/late-$check-$slow.out" >&2
    echo "$check passes an answer after $slow s" >&2
    wrong=1
  fi
  if grep -qF "$reason" "$TEST_ROOT/late-$check-$quick.out"; then
    tail -20 "$TEST_ROOT/late-$check-$quick.out" >&2
    echo "$check fails an answer after $quick s" >&2
    wrong=1
  fi
done <<<"$answers"
((wrong == 0)) || fail "a check above does not fail as it has to"

echo "The smoke checks wait for what they need, and an event that never comes fails them."
