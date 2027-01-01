#!/usr/bin/env bash
# Negative controls for the compact-mode verdict of smoke-linux-window-geometry.sh (#858).
#
# The verdict must come from a settled compact snapshot, not from the first record that
# shows the compact play control: a transient overlap published mid-transition must not
# fail the smoke, while an overlap that is still there once the layout settles must.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
SMOKE="$ROOT/scripts/smoke-linux-window-geometry.sh"
TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# The verdict sleeps between two polls. This `sleep` returns at once and first publishes
# what the case planned for that poll. Nothing runs beside the verdict: a writer that kept
# time by the clock lost the race on a busy runner.
export OKP_TEST_PLAN="$TEST_ROOT/plan"
mkdir -p "$TEST_ROOT/bin"
cat >"$TEST_ROOT/bin/sleep" <<'SLEEP'
#!/usr/bin/env bash
poll=$(($(<"$OKP_TEST_PLAN/polls") + 1))
printf '%s\n' "$poll" >"$OKP_TEST_PLAN/polls"
if [[ -f "$OKP_TEST_PLAN/$poll" ]]; then
  cat "$OKP_TEST_PLAN/$poll" >>"$OKP_TEST_PLAN/log"
fi
SLEEP
chmod +x "$TEST_ROOT/bin/sleep"
export PATH="$TEST_ROOT/bin:$PATH"

export COMPACT_SETTLE_POLLS=6
export COMPACT_DEADLINE_POLLS=60

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

# One full compact snapshot. The play control sits in the middle of a 480x270 window;
# "clear" puts the drag target in the strip above it, "overlap" spreads it across the
# whole video, over the play control.
snapshot() {
  local seq="$1" drag="$2" interactive="${3:-1}"
  local drag_rect
  case "$drag" in
    clear) drag_rect='local-x=0.0 local-y=40.0 w=480.0 h=50.0' ;;
    overlap) drag_rect='local-x=0.0 local-y=40.0 w=480.0 h=190.0' ;;
    hidden) drag_rect='local-x=16.0 local-y=8.0 w=448.0 h=254.0' ;;
    none) drag_rect='' ;;
    *) fail "unknown drag shape $drag" ;;
  esac
  printf 'interaction: geometry part=window reason=layout seq=%s w=480.0 h=270.0\n' "$seq"
  printf 'interaction: geometry part=video reason=layout seq=%s local-x=0.0 local-y=0.0 w=480.0 h=270.0 interactive=1\n' "$seq"
  printf 'interaction: geometry part=compact-play reason=layout seq=%s local-x=218.0 local-y=113.0 w=44.0 h=44.0 interactive=%s\n' "$seq" "$interactive"
  if [[ -n "$drag_rect" ]]; then
    printf 'interaction: geometry part=drag-target reason=layout seq=%s %s interactive=1\n' "$seq" "$drag_rect"
  fi
}

# Starts a case: no polls yet and nothing planned.
begin() {
  rm -rf "$OKP_TEST_PLAN"
  mkdir "$OKP_TEST_PLAN"
  echo 0 >"$OKP_TEST_PLAN/polls"
  log="$OKP_TEST_PLAN/log"
}

# Publishes a snapshot right after the given poll.
at_poll() {
  local poll="$1"
  shift
  snapshot "$@" >"$OKP_TEST_PLAN/$poll"
}

# Runs the verdict and records its exit code and stderr.
verdict() {
  set +e
  "$SMOKE" --compact-verdict "$log" >"$TEST_ROOT/out" 2>"$TEST_ROOT/err"
  status=$?
  set -e
}

expect_pass() {
  local name="$1"
  (( status == 0 )) || fail "$name: expected pass, got exit $status: $(<"$TEST_ROOT/err")"
  printf 'ok: %s\n' "$name"
}

expect_fail() {
  local name="$1" message="$2"
  (( status != 0 )) || fail "$name: expected failure, got pass: $(<"$TEST_ROOT/out")"
  grep -qF "$message" "$TEST_ROOT/err" || fail "$name: missing '$message' in: $(<"$TEST_ROOT/err")"
  printf 'ok: %s\n' "$name"
}

# 1. A settled clear record passes.
begin
snapshot 1 clear >"$log"
verdict
expect_pass 'settled clear compact record'
grep -qx 'compact_seq=1' "$TEST_ROOT/out" || fail 'settled clear: verdict did not report seq 1'

# 2. Negative control: a settled record whose drag target covers the play control fails.
begin
snapshot 1 overlap >"$log"
verdict
expect_fail 'settled overlapping compact record' 'the compact drag target overlaps the compact play control'

# 3. The flake from #858: an overlapping record published mid-transition, replaced by a
#    clear one shortly after. The first-record verdict failed here; the settled one must
#    read the later snapshot and pass.
begin
snapshot 1 overlap >"$log"
at_poll 3 2 clear
verdict
expect_pass 'transient overlap replaced by a settled clear record'
grep -qx 'compact_seq=2' "$TEST_ROOT/out" || fail 'transition: verdict did not read the settled seq 2'

# 4. The reverse must still fail: a clear record that is replaced by an overlapping one
#    before it settled is not evidence, so waiting cannot hide a real overlap.
begin
snapshot 1 clear >"$log"
at_poll 3 2 overlap
verdict
expect_fail 'clear record replaced by a settled overlap' 'the compact drag target overlaps the compact play control'

# 5. A record that keeps changing never yields a verdict, it fails as unsettled, although
#    each one holds for almost as many polls as a settled one needs.
begin
snapshot 1 overlap >"$log"
for poll in $(seq 6 6 "$COMPACT_DEADLINE_POLLS"); do
  at_poll "$poll" "$poll" clear
done
verdict
expect_fail 'compact record that never settles' 'the compact geometry record never settled'

# 6. No compact play plane at all is reported as missing, not as a pass.
begin
printf 'interaction: geometry part=window reason=map seq=1 w=480.0 h=270.0\n' >"$log"
verdict
expect_fail 'no compact record' 'no compact geometry record with interactive Play was published'

# 7. A settled record with no drag target at all is clear (nothing can cover a control).
begin
snapshot 1 none >"$log"
verdict
expect_pass 'settled compact record without a drag target'

# 8. Auto-hide leaves the Play allocation mapped. It can outlast the settle period
#    before pointer movement is processed and makes the control targetable again.
begin
snapshot 4 hidden 0 >"$log"
at_poll 12 5 clear
verdict
expect_pass 'hidden Play can overlap the drag target until revealed'
grep -qx 'compact_seq=5' "$TEST_ROOT/out" || fail 'auto-hide: verdict did not use the revealed record'

# 9. The same starting sample can also be followed by an actual interactive overlap.
begin
snapshot 4 hidden 0 >"$log"
at_poll 12 5 hidden 1
verdict
expect_fail 'revealed Play still overlapping the drag target' 'the compact drag target overlaps the compact play control'
grep -qx 'compact_seq=5' "$TEST_ROOT/out" || fail 'auto-hide: overlap was not judged on the revealed record'

echo 'window-geometry compact settle tests passed'
