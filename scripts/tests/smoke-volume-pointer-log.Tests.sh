#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/scripts/smoke-volume-pointer-log.sh"
log="$(mktemp)"
trap 'rm -f "$log"' EXIT

expect_latest() {
  local label="$1" expected="$2" actual
  actual="$(last_line release 2 "$log")"
  if [[ "$actual" != "$expected" ]]; then
    printf 'FAIL %s: expected <%s>, got <%s>\n' "$label" "$expected" "$actual" >&2
    exit 1
  fi
  printf 'PASS %s\n' "$label"
}

complete='interaction: volume-pointer phase=release pointer=14.00 thumb-center=13.00 fill-end=13.65 level=12.00 track-width=114'
printf '%s\n' "$complete" >"$log"
printf '%s' 'interaction: volume-pointer phase=release pointer=14.00 thumb-center=' >>"$log"
expect_latest 'thumb-center is half written' ''
printf '%s' '13.00 fill-end=13.65 level=12.00 track-width=114' >>"$log"
expect_latest 'all fields are written but the newline is pending' ''
printf '\n' >>"$log"
expect_latest 'trough-click-14 is complete' "$complete"
printf '%s\n' 'interaction: volume-pointer phase=release pointer=14.00 thumb-center= track-width=114' >>"$log"
expect_latest 'malformed record cannot replace the complete line' "$complete"
