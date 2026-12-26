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
smoke-linux-lyrics-session.sh|this never came: Synced: interaction: lyrics-active=2
smoke-linux-lyrics-lookup.sh|this never came: echo-lookup.log: interaction: lyrics-view=
smoke-linux-open-url-session.sh|this never came: missing: the player's window
smoke-linux-media-info-session.sh|this never came: the film is loaded
smoke-linux-screenshots-session.sh|this never came: the film is loaded
smoke-linux-ab-loop-session.sh|this never came: playlist-smoke: file-loaded loop
smoke-linux-save-m3u-session.sh|this never came: playlist-smoke: file-loaded Clip 1.mp4
smoke-linux-clip-export-session.sh|this never came: interaction: clip-export-dialog=open
smoke-linux-save-video-session.sh|this never came: interaction: save-video-stage=Downloading video
CHECKS
((wrong == 0)) || fail "a check above does not fail as it has to"

echo "The smoke checks wait for what they need, and an event that never comes fails them."
