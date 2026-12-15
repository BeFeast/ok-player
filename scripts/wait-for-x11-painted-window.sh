#!/usr/bin/env bash
# Capture an X11 window only once GTK has painted it (#1217).
#
# A window can be mapped and viewable before GTK draws its first frame, so one
# capture taken a fixed time after the window appears can come back as a single
# flat colour on a slow runner. This helper samples the live window until it
# carries more than OKP_PAINT_MIN_COLOURS colours and two consecutive painted
# samples are pixel-identical (the frame has settled), within a bounded deadline
# and only while the owning process is alive.
#
# It recovers from exactly one thing: a first paint that arrives late. A window
# that stays blank until the deadline, a process that exits first, a failed
# capture and a ready marker that never shows up all fail, and the first and last
# samples are kept next to the output for the report.
#
# usage: wait-for-x11-painted-window.sh <pid> <window-id> <out.png> <diagnostics>
#                                       [<app-log> <ready-regex>]
#
# With <app-log> and <ready-regex>, sampling starts only after the log carries a
# line matching the extended regex (the shell's own record of what it shows).
set -euo pipefail

usage='usage: wait-for-x11-painted-window.sh <pid> <window-id> <out.png> <diagnostics> [<app-log> <ready-regex>]'
APP_PID="${1:?$usage}"
WINDOW_ID="${2:?$usage}"
OUT_PNG="${3:?$usage}"
DIAGNOSTICS="${4:?$usage}"
APP_LOG="${5:-}"
READY_REGEX="${6:-}"
DEADLINE_SECONDS="${OKP_PAINT_WAIT_DEADLINE:-30}"
INTERVAL="${OKP_PAINT_WAIT_INTERVAL:-0.25}"
MIN_COLOURS="${OKP_PAINT_MIN_COLOURS:-16}"

if [[ -n "$APP_LOG" && -z "$READY_REGEX" ]]; then
  echo "$usage" >&2
  exit 64
fi

stem="${OUT_PNG%.png}"
sample="$stem-sample.png"
first="$stem-first.png"
last="$stem-last.png"
rm -f "$OUT_PNG" "$sample" "$first" "$last"
: >"$DIAGNOSTICS"

now_ms() {
  local t="${EPOCHREALTIME/[.,]/}"
  printf '%s\n' "$((t / 1000))"
}

started_ms="$(now_ms)"
deadline_ms=$((started_ms + DEADLINE_SECONDS * 1000))
samples=0
first_colours=""
last_colours=""
previous_signature=""
ready_ms=""

diag() { printf '%s\n' "$@" >>"$DIAGNOSTICS"; }

give_up() {
  local reason="$1"
  [[ -f "$sample" ]] && cp -f "$sample" "$last"
  diag "status=fail" "reason=$reason" "samples=$samples" \
    "first_sample_colours=${first_colours:-none}" "last_sample_colours=${last_colours:-none}" \
    "elapsed_ms=$(( $(now_ms) - started_ms ))"
  rm -f "$sample"
  echo "the window $WINDOW_ID was not painted: $reason" \
    "(samples=$samples first=${first_colours:-none} last=${last_colours:-none} colours)" >&2
  exit 1
}

while :; do
  if ! kill -0 "$APP_PID" 2>/dev/null; then
    give_up "process $APP_PID exited before the window painted"
  fi
  if (( $(now_ms) > deadline_ms )); then
    if [[ -z "$ready_ms" && -n "$APP_LOG" ]]; then
      give_up "no line matching the ready marker within ${DEADLINE_SECONDS}s"
    fi
    give_up "still at most $MIN_COLOURS colours after ${DEADLINE_SECONDS}s"
  fi

  if [[ -z "$ready_ms" ]]; then
    if [[ -n "$APP_LOG" ]] && ! grep -Eq -- "$READY_REGEX" "$APP_LOG" 2>/dev/null; then
      sleep "$INTERVAL"
      continue
    fi
    ready_ms="$(now_ms)"
    diag "ready_after_ms=$((ready_ms - started_ms))"
  fi

  if ! capture_err="$(import -window "$WINDOW_ID" "$sample" 2>&1)"; then
    diag "capture_error=${capture_err//$'\n'/ }"
    give_up "capturing window $WINDOW_ID failed"
  fi
  measured=""
  if ! measured="$(identify -format '%k %#\n' "$sample" 2>&1)" \
      || ! [[ "${measured%%$'\n'*}" =~ ^([0-9]+)\ ([0-9a-fA-F]+)$ ]]; then
    diag "identify_output=${measured//$'\n'/ }"
    give_up "the capture of window $WINDOW_ID could not be read"
  fi
  colours="${BASH_REMATCH[1]}"
  signature="${BASH_REMATCH[2]}"
  samples=$((samples + 1))
  last_colours="$colours"
  diag "sample=$samples at_ms=$(( $(now_ms) - started_ms )) colours=$colours"
  if [[ -z "$first_colours" ]]; then
    first_colours="$colours"
    cp -f "$sample" "$first"
  fi

  if (( colours > MIN_COLOURS )); then
    if [[ "$signature" == "$previous_signature" ]]; then
      mv -f "$sample" "$OUT_PNG"
      diag "status=painted" "samples=$samples" "first_sample_colours=$first_colours" \
        "colours=$colours" "elapsed_ms=$(( $(now_ms) - started_ms ))"
      exit 0
    fi
    previous_signature="$signature"
  else
    previous_signature=""
  fi
  sleep "$INTERVAL"
done
