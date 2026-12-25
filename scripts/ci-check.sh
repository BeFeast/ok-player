#!/usr/bin/env bash
# One check of the job "Linux smokes" in .forgejo/workflows/rust.yml (#1577).
#
# ci-check.sh [--needs NAME] [--provides NAME] COMMAND [ARGUMENT...]
#     Runs COMMAND, records its result and time, and exits with its status. A failed check
#     therefore turns its own step, and the job, red without any help from the list below.
#     --provides  the checks that need NAME run only after this command passed.
#     Status 75 means that the machine was not ready, say without a display or a window
#     manager, so nothing is known about the check: it is run once more, and the list says
#     so. After a second 75 it fails, with the machine named as the reason.
#     --needs     without NAME, COMMAND is recorded as not run and the step exits 0: the
#                 job is already red because of the step that should have provided it.
#
# ci-check.sh --report
#     Prints what failed, what did not run and how long everything took. Exits 1 unless
#     every recorded check passed.
set -euo pipefail

state="${RUNNER_TEMP:?}/ci-checks"
mkdir -p "$state"
results="$state/results.tsv"

if [[ "${1:-}" == --report ]]; then
  [[ -s "$results" ]] || { echo "No check was recorded." >&2; exit 1; }
  awk -F '\t' '
    { count[$1]++; lines[$1] = lines[$1] sprintf("  %5d s  %s\n", $2, $3) }
    END {
      printf "Passed:\n%s", lines["passed"]
      if (count["again"]) printf "\nMachine was not ready, run again:\n%s", lines["again"]
      if (count["not run"]) printf "\nNot run:\n%s", lines["not run"]
      if (count["failed"]) printf "\nFAILED:\n%s", lines["failed"]
      printf "\n%d passed, %d failed, %d not run\n", count["passed"], count["failed"], count["not run"]
      exit count["passed"] + count["again"] != NR
    }' "$results"
  exit
fi

needs="" provides=""
while [[ "${1:-}" == --* ]]; do
  case "$1" in
    --needs) needs="$2" ;;
    --provides) provides="$2" ;;
    *) echo "unknown option: $1" >&2; exit 64 ;;
  esac
  shift 2
done
[[ $# -gt 0 ]] || { echo "no command" >&2; exit 64; }

label="${provides:-$*}"
if [[ -n "$needs" && ! -e "$state/$needs.ready" ]]; then
  echo "NOT RUN: $label needs \"$needs\", which failed or did not run."
  printf 'not run\t0\t%s (needs %s)\n' "$label" "$needs" >>"$results"
  exit 0
fi

started=$SECONDS status=0
"$@" || status=$?
if [[ $status -eq 75 ]]; then
  echo "MACHINE NOT READY (exit 75): $label is run once more."
  printf 'again\t%d\t%s\n' "$((SECONDS - started))" "$label" >>"$results"
  started=$SECONDS status=0
  "$@" || status=$?
fi
if [[ $status -eq 0 ]]; then
  [[ -z "$provides" ]] || : >"$state/$provides.ready"
  result=passed
else
  result=failed
  if [[ $status -eq 75 ]]; then
    label+=" (exit 75 twice: the machine was not ready, not the player's fault)"
    echo "MACHINE NOT READY twice: $label"
  else
    label+=" (exit $status)"
  fi
fi
printf '%s\t%d\t%s\n' "$result" "$((SECONDS - started))" "$label" >>"$results"
exit "$status"
