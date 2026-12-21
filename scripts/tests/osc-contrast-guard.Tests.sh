#!/usr/bin/env bash
# The narrow-width OSC-presence guard must measure contrast against the video
# plane of the same capture. The old guard compared the OSC mean with the
# constant 0.055, which the fixture's own video plane (0x101010 = 0.0627)
# exceeds, so a crop of pure video with no OSC painted satisfied it (#706).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
SMOKE=scripts/smoke-linux-narrow-width.sh

fail_count=0
check() {
  # check <label> <expected: ok|reject> <osc_mean> <video_mean>
  local label="$1" want="$2" osc="$3" video="$4" got=reject
  if osc_surface_contrast_ok "$osc" "$video"; then got=ok; fi
  if [[ "$got" == "$want" ]]; then
    printf 'PASS %s\n' "$label"
  else
    printf 'FAIL %s: wanted %s, got %s\n' "$label" "$want" "$got"
    fail_count=$((fail_count + 1))
  fi
}

# The guard under test, lifted from the smoke so it runs without a display.
guard_source="$(sed -n '/^OSC_MIN_CONTRAST=/,/^}/p' "$SMOKE")"
if [[ -z "$guard_source" ]]; then
  echo "FAIL the smoke defines no osc_surface_contrast_ok"
  exit 1
fi
eval "$guard_source"

video=0.0627 # 0x101010, the fixture's video plane

# Pure video, no OSC painted (the zero-opacity build of #704): the measured
# OSC crop equals the plane, so the guard must fail on its own.
check "pure video plane has no OSC" reject "$video" "$video"
# A crop darker than the plane cannot be an elevated surface either.
check "a darker crop is not an OSC" reject 0.0300 "$video"
# The old constant would have passed this: above 0.055 but not above the plane.
check "a mean between the old constant and the plane is rejected" reject 0.0630 "$video"
# A real capture: osc 0.0747 over the 0.0627 plane.
check "a painted OSC passes" ok 0.0747 "$video"

# Negative control: put the old fixed threshold back and prove the pure-video
# case would then have passed, i.e. these cases can see the defect.
old_guard() { awk -v mean="$1" 'BEGIN { exit !(mean > 0.055) }'; }
if old_guard "$video"; then
  printf 'PASS control: the old constant guard accepts pure video\n'
else
  printf 'FAIL control: the old constant guard no longer accepts pure video\n'
  fail_count=$((fail_count + 1))
fi

((fail_count == 0)) || exit 1
echo "OSC contrast guard tests passed"
