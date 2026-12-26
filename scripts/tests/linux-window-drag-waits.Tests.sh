#!/usr/bin/env bash
# When smoke-linux-window-drag.sh takes the player for ready. A stand-in writes the log of a player
# that is slow, or never ready, and the check's own functions read it.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
SMOKE="$ROOT/scripts/smoke-linux-window-drag.sh"
TEST_ROOT="$(mktemp -d)"
player=""
trap '[[ -z "$player" ]] || kill "$player" 2>/dev/null || true; rm -rf "$TEST_ROOT"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# The functions of the check, and nothing that it runs.
functions="$TEST_ROOT/functions.sh"
for name in part home_is_shown wait_until film_is_in_front home_bar_is_published size_has_settled \
  moved_from now_ms pull_until_moved; do
  awk -v name="  $name() {" '$0 == name { copy = 1 } copy { print } copy && $0 == "  }" { exit }' \
    "$SMOKE" >>"$functions"
  grep -q "^  $name() {" "$functions" || fail "the check has no function $name"
done
# shellcheck disable=SC1090
source "$functions"

home='interaction: geometry part=welcome local-x=0 local-y=0 w=900 h=600 interactive=1'
no_home='interaction: geometry part=welcome local-x=0 local-y=0 w=900 h=600 interactive=0'
loaded='playlist-smoke: file-loaded film.mkv index=Some(0) count=1'
log="$TEST_ROOT/player.log"

# start COMMANDS: a player that does this and then stays.
start() {
  : >"$log"
  bash -c "$1"$'\n''sleep 60' >>"$log" 2>&1 &
  player=$!
  app_pid=$player
}

stop() {
  kill "$player" 2>/dev/null || true
  wait "$player" 2>/dev/null || true
  player=""
}

# A film that is on its way: Home is gone already, and the engine has nothing yet.
start "echo '$no_home'"
until grep -q part=welcome "$log"; do sleep 0.05; done
film_is_in_front "$log" && fail "nothing is loaded, and it was taken for the film"
stop

# The film comes late: first there is only Home, then the engine has the film behind it.
# Each step has a gate of its own: a second read of the same one can end with the first writer.
loads="$TEST_ROOT/loads" leaves="$TEST_ROOT/leaves"
mkfifo "$loads" "$leaves"
start "echo '$home'; read -r _ <'$loads'; echo '$loaded'; read -r _ <'$leaves'; echo '$no_home'"
until grep -q part=welcome "$log"; do sleep 0.05; done
film_is_in_front "$log" && fail "Home is up and nothing is loaded"
echo go >"$loads"
until grep -q file-loaded "$log"; do sleep 0.05; done
film_is_in_front "$log" && fail "Home still covers the film"
(wait_until "the film is in front" "$log" film_is_in_front "$log"; date +%s%N >"$TEST_ROOT/waited") &
waits=$!
sleep 0.5
[[ ! -e "$TEST_ROOT/waited" ]] || fail "it did not wait for Home to go"
echo go >"$leaves"
wait "$waits" || fail "it missed the film"
[[ -s "$TEST_ROOT/waited" ]] || fail "it did not say that the film is there"
stop

# The player ends before it is ready. The check stops at once and shows what the player said last.
start "echo '$home'; echo 'libmpv: no video output'; exit 3"
from=$SECONDS
if (wait_until "the film is in front" "$log" film_is_in_front "$log") 2>"$TEST_ROOT/said"; then
  fail "a player that has ended was taken for ready"
fi
((SECONDS - from < 15)) || fail "it waited to the end for a player that has ended"
grep -q 'did not get to this point: the film is in front' "$TEST_ROOT/said" || fail "no reason given"
grep -q 'libmpv: no video output' "$TEST_ROOT/said" || fail "the last words are missing"
stop

# The window still takes the shape of the film.
sizes="$TEST_ROOT/sizes"
window_geometry() {
  echo x >>"$sizes"
  if (($(wc -l <"$sizes") < $1)); then echo "0 0 900 600"; else echo "0 0 960 540"; fi
}
: >"$sizes"
size_has_settled 4 && fail "a size that changes was taken for the last one"
: >"$sizes"
size_has_settled 1 || fail "a size that stays was not taken"

# The window manager takes the pointer late: the window follows from the fifth step on. The button
# stays down until then, and a window that never follows is a failure.
steps="$TEST_ROOT/steps"
follows_from=5
xdotool() { echo x >>"$steps"; }
window_geometry() {
  local count
  count=$(wc -l <"$steps")
  if ((count < follows_from)); then echo "80 80 960 540"; else echo "$((80 + 9 * count)) 80 960 540"; fi
}
app_pid=$$
: >"$steps"
pull_until_moved window 80 80 || fail "a window that follows late was given up"
(($(wc -l <"$steps") >= follows_from)) || fail "the pull ended before the window moved"
follows_from=100000
: >"$steps"
sleep() { :; } # all its steps, and in no time
pull_until_moved window 80 80 && fail "a window that never moved was taken for moved"
unset -f sleep

# It follows, and too late: on the eighth step, of a tenth of a second each.
follows_from=8
: >"$steps"
OKP_MOVE_LIMIT_MS=400 pull_until_moved window 80 80 && fail "a window that follows too late was taken"
((took > 400)) || fail "the time is not told: $took"
: >"$steps"
pull_until_moved window 80 80 || fail "a window that follows within the limit was given up"
((took >= 700 && took <= 10000)) || fail "the time is wrong: $took"

echo "The drag check waits for the film, for the size and for the window to follow, and not for a player that is gone."
