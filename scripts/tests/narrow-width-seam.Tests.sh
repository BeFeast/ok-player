#!/usr/bin/env bash
# The narrow-width smoke aims at the overflow entry and its seam using the
# rectangles the bar publishes, not offsets measured from the window edge.
#
# This exists because the offsets were wrong and the failure looked like a
# product defect: after #730 the bar tightens its gaps (16->8) and pill inset
# (14->8) as the window narrows, so `width - 14 - 34` pointed 6px left of the
# real overflow entry and the seam crop landed squarely on the volume glyph.
# The candidate lane then failed 15 captures out of 15 with "no disjoint seam",
# on a bar that was laid out correctly.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
SMOKE=scripts/smoke-linux-narrow-width.sh

pass_count=0
fail_count=0
pass() { printf 'PASS %s\n' "$1"; pass_count=$((pass_count + 1)); }
fail() { printf 'FAIL %s: %s\n' "$1" "$2"; fail_count=$((fail_count + 1)); }

# The block under test, lifted from the smoke so the arithmetic runs without a
# built binary or a display.
block="$(sed -n '/^overflow_x=""$/,/^echo "overflow=/p' "$SMOKE")"
if [[ -z "$block" ]]; then
  fail "the smoke still derives the overflow entry from published geometry" "block not found"
  exit 1
fi
pass "the seam derivation is present in the smoke"

if grep -qE 'overflow_x=\$\(\(width' "$SMOKE"; then
  fail "the overflow entry must not be computed from the window width" \
    "an edge-relative offset misses the entry once the bar tightens its inset"
else
  pass "the overflow entry is not computed from the window width"
fi

# The smoke's own readers, lifted the same way, so the block reads the fixture
# exactly as it reads a live record.
eval "$(sed -n '/^geometry_field() {$/,/^}$/p' "$SMOKE")"
eval "$(sed -n '/^plane_is_current() {$/,/^}$/p' "$SMOKE")"
if ! declare -F geometry_field >/dev/null || ! declare -F plane_is_current >/dev/null; then
  fail "the smoke defines geometry_field and plane_is_current" "not found"
  exit 1
fi

# Block actually executed; the negative controls below swap in a mutated copy.
RUN_BLOCK="$block"
# Window width fed to the block; the result must not depend on it.
WINDOW_WIDTH=480

run_case() {
  # run_case <label> <volume_right> <overflow_x> <expect_gap> <expect_seam_x> <expect_seam_w>
  local label="$1" volume_right="$2" overflow="$3" want_gap="$4" want_seam_x="$5" want_seam_w="$6"
  local T; T="$(mktemp -d)"
  local OUT_DIR="$T"
  # The shape the shell really publishes: indexed plane names, window-local
  # `local-x`, and `w`/`h` rather than `width`/`height`. Getting these wrong is
  # what made the first attempt at this fix report "no osc-overflow rectangle"
  # in the lane, so the fixture mirrors a real record line for line.
  {
    printf 'interaction: geometry part=window reason=configure seq=3 origin=window x=0 y=0 w=480 h=540 scale=1 fullscreen=false maximized=false compact=false\n'
    printf 'interaction: geometry part=osc-play-0 reason=configure seq=3 local-x=16 local-y=481 w=34 h=34 x=16 y=481 interactive=true\n'
    printf 'interaction: geometry part=osc-volume-0 reason=configure seq=3 local-x=%s local-y=481 w=34 h=34 x=%s y=481 interactive=true\n' \
      "$((volume_right - 34))" "$((volume_right - 34))"
    printf 'interaction: geometry part=osc-overflow-0 reason=configure seq=3 local-x=%s local-y=481 w=34 h=34 x=%s y=481 interactive=true\n' \
      "$overflow" "$overflow"
  } >"$T/app.log"

  local width="$WINDOW_WIDTH" out status
  set +e
  out="$(eval "$RUN_BLOCK" 2>&1)"
  status=$?
  set -e
  rm -rf "$T"

  if (( status != 0 )); then
    if [[ "$want_gap" == "reject" ]]; then
      pass "$label is rejected: ${out}"
    else
      fail "$label" "exited ${status}: ${out}"
    fi
    return
  fi
  if [[ "$want_gap" == "reject" ]]; then
    fail "$label must be rejected" "$out"
    return
  fi
  if [[ "$out" == "overflow=${overflow}+34 neighbour-right=${volume_right} gap=${want_gap}px seam=${want_seam_x}+${want_seam_w}" ]]; then
    pass "$label aims at the published gap"
  else
    fail "$label" "$out"
  fi
}

# The tightened layout the candidate lane actually failed on: gap 8px.
run_case "the tightened bar" 430 438 8 432 4
# The roomy layout, gap 16px - the shape the old offsets were written for.
run_case "the roomy bar" 422 438 16 428 4
# Controls flush against each other: that is the defect the seam exists to catch.
run_case "a bar whose controls share bounds" 438 438 reject "" ""

# Gap boundaries: 8 is the first 4px seam, 7 the last 2px one, 4 the smallest
# gap that is accepted, 3 the largest that is rejected.
run_case "a gap of exactly 8px" 430 438 8 432 4
run_case "a gap of 7px" 431 438 7 433 2
run_case "a gap of 4px" 434 438 4 435 2
run_case "a gap of 3px" 435 438 reject "" ""

# The result must come from the published rectangles, not from the window width:
# the same geometry under a very different width gives the same seam.
WINDOW_WIDTH=900
run_case "the tightened bar in a wider window" 430 438 8 432 4
WINDOW_WIDTH=480

# Stale planes (#740). Every publish emits the whole record, so a plane that
# left the bar keeps only an older sequence in the log. run_stale feeds a seq 3
# record with play, volume and overflow, then a complete seq 4 record built from
# the given planes.
run_stale() {
  # run_stale <label> <expect: reject|exact output> <seq-4 planes...>
  local label="$1" want="$2"; shift 2
  local T; T="$(mktemp -d)"
  local OUT_DIR="$T" plane
  {
    printf 'interaction: geometry part=window reason=configure seq=3 origin=window x=0 y=0 w=480 h=540 scale=1 fullscreen=false maximized=false compact=false\n'
    printf 'interaction: geometry part=osc-play-0 reason=configure seq=3 local-x=16 local-y=481 w=34 h=34 x=16 y=481 interactive=true\n'
    printf 'interaction: geometry part=osc-volume-0 reason=configure seq=3 local-x=396 local-y=481 w=34 h=34 x=396 y=481 interactive=true\n'
    printf 'interaction: geometry part=osc-overflow-0 reason=configure seq=3 local-x=438 local-y=481 w=34 h=34 x=438 y=481 interactive=true\n'
    printf 'interaction: geometry part=window reason=configure seq=4 origin=window x=0 y=0 w=480 h=540 scale=1 fullscreen=false maximized=false compact=false\n'
    for plane in "$@"; do
      case "$plane" in
        play) printf 'interaction: geometry part=osc-play-0 reason=configure seq=4 local-x=16 local-y=481 w=34 h=34 x=16 y=481 interactive=true\n' ;;
        volume) printf 'interaction: geometry part=osc-volume-0 reason=configure seq=4 local-x=396 local-y=481 w=34 h=34 x=396 y=481 interactive=true\n' ;;
        overflow) printf 'interaction: geometry part=osc-overflow-0 reason=configure seq=4 local-x=438 local-y=481 w=34 h=34 x=438 y=481 interactive=true\n' ;;
      esac
    done
  } >"$T/app.log"
  local width="$WINDOW_WIDTH" out status
  set +e
  out="$(eval "$RUN_BLOCK" 2>&1)"
  status=$?
  set -e
  rm -rf "$T"
  if [[ "$want" == "reject" ]]; then
    if (( status != 0 )) && [[ "$out" == *"no current osc-overflow rectangle"* ]]; then
      pass "$label is rejected: ${out}"
    else
      fail "$label must fail on the missing overflow entry" "status ${status}: ${out}"
    fi
  elif (( status == 0 )) && [[ "$out" == "$want" ]]; then
    pass "$label aims at the current planes"
  else
    fail "$label" "status ${status}: ${out}"
  fi
}

# The regression the smoke exists to catch: the settled record dropped the
# overflow entry. The seq 3 rectangle must not stand in for it.
run_stale "a settled record without the overflow entry" reject play volume
# A complete settled record still passes.
run_stale "a settled record with every plane" \
  "overflow=438+34 neighbour-right=430 gap=8px seam=432+4" play volume overflow
# A neighbour that left the bar must not be measured against: the seam is taken
# from the nearest current control (play), not the stale volume rectangle.
run_stale "a settled record whose volume control left" \
  "overflow=438+34 neighbour-right=50 gap=388px seam=242+4" play overflow

# Negative controls: break the rule in a copy of the block and prove the cases
# above notice. A control that still passes means the cases cannot see the rule.
control() {
  # control <label> <sed-expression>
  local label="$1" expr="$2" mutated before_pass="$pass_count" before_fail="$fail_count"
  mutated="$(sed -E "$expr" <<<"$block")"
  if [[ "$mutated" == "$block" ]]; then
    fail "control: $label" "the mutation did not change the block"
    return
  fi
  RUN_BLOCK="$mutated"
  run_case "control ($label), roomy gap" 422 438 16 428 4 >/dev/null
  run_case "control ($label), tightened gap" 430 438 8 432 4 >/dev/null
  run_case "control ($label), 7px gap" 431 438 7 433 2 >/dev/null
  run_case "control ($label), flush controls" 438 438 reject "" "" >/dev/null
  RUN_BLOCK="$block"
  local caught=$((fail_count - before_fail))
  pass_count=$before_pass
  fail_count=$before_fail
  if (( caught > 0 )); then
    pass "control: breaking '$label' is caught"
  else
    fail "control: $label" "the broken block still passed every case"
  fi
}
control "wide seam threshold" 's/gap >= 8/gap >= 99/'
control "narrow seam threshold" 's/seam_w=2/seam_w=4/'
control "flush rejection" 's/gap < 4/gap < 0/'
control "seam centring" 's/\(gap - seam_w\) \/ 2/gap - seam_w/'
control "neighbour ordering" 's/right > neighbour_right/right < neighbour_right/'

# The stale-plane guards: dropping either must be caught by the two-sequence cases.
stale_control() {
  # stale_control <label> <sed-expression>
  local label="$1" expr="$2" mutated before_pass="$pass_count" before_fail="$fail_count"
  mutated="$(sed -E "$expr" <<<"$block")"
  if [[ "$mutated" == "$block" ]]; then
    fail "control: $label" "the mutation did not change the block"
    return
  fi
  RUN_BLOCK="$mutated"
  run_stale "control ($label), overflow dropped" reject play volume >/dev/null
  run_stale "control ($label), volume dropped" \
    "overflow=438+34 neighbour-right=50 gap=388px seam=242+4" play overflow >/dev/null
  RUN_BLOCK="$block"
  local caught=$((fail_count - before_fail))
  pass_count=$before_pass
  fail_count=$before_fail
  if (( caught > 0 )); then
    pass "control: breaking '$label' is caught"
  else
    fail "control: $label" "the broken block still passed every case"
  fi
}
stale_control "current overflow guard" 's/^if plane_is_current osc-overflow-0; then/if true; then/'
stale_control "current neighbour guard" 's/^  plane_is_current "\$plane" \|\| continue$/  :/'

printf '\n%s passed, %s failed\n' "$pass_count" "$fail_count"
((fail_count == 0)) || exit 1
echo "Narrow-width seam aiming tests passed"
