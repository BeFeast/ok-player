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

echo "A wait lasts as long as it takes, and an event that never comes is told."
