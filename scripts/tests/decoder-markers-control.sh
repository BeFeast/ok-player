#!/usr/bin/env bash
# Behavioural self-test and negative control for the no-DRI smoke's
# decoder-marker observation (scripts/decoder_markers.py).
#
# Proves that:
#   1. a clean session log passes with notice_count=0 and fatal_count=0,
#   2. a log containing only runtime notices passes with the notice count recorded,
#   3. an injected fatal EOF decoder marker fails with exit code 3 and the
#      dedicated assertion message,
#   4. an injected fatal EndFile::Error decoder marker alongside a runtime notice
#      fails with exit code 3 and records both counts, and
#   5. free-text lines mentioning `okp-decoder: fatal` mid-line do not cause a
#      false positive.
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
CHECKER="$ROOT/scripts/decoder_markers.py"

command -v python3 >/dev/null 2>&1 || {
  echo "Missing required tool: python3" >&2
  exit 127
}

WORK="$(mktemp -d "${TMPDIR:-/tmp}/okp-decoder-markers.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

failures=0

run_case() {
  local label="$1" log_file="$2" expected_status="$3" expected_notice="$4" expected_fatal="$5" expected_stderr="${6:-}"
  local out_json="$WORK/out.json" err_file="$WORK/err.log" status=0
  python3 "$CHECKER" "$log_file" --json >"$out_json" 2>"$err_file" || status=$?

  if [[ "$status" != "$expected_status" ]]; then
    echo "FAIL $label: expected exit status $expected_status, got $status" >&2
    sed -e 's/^/    stdout: /' "$out_json" >&2
    sed -e 's/^/    stderr: /' "$err_file" >&2
    failures=$((failures + 1))
    return
  fi

  if ! python3 - "$out_json" "$expected_notice" "$expected_fatal" "$expected_status" <<'PY'
import json
import sys
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text())
expected_notice = int(sys.argv[2])
expected_fatal = int(sys.argv[3])
expected_status = "fail" if int(sys.argv[4]) == 3 else "pass"
assert data["notice_count"] == expected_notice, data
assert data["fatal_count"] == expected_fatal, data
assert data["status"] == expected_status, data
PY
  then
    echo "FAIL $label: unexpected JSON output" >&2
    sed -e 's/^/    stdout: /' "$out_json" >&2
    failures=$((failures + 1))
    return
  fi

  if [[ -n "$expected_stderr" ]] && ! grep -qF "$expected_stderr" "$err_file"; then
    echo "FAIL $label: expected stderr to contain: $expected_stderr" >&2
    sed -e 's/^/    stderr: /' "$err_file" >&2
    failures=$((failures + 1))
    return
  fi

  echo "ok $label"
}

cat >"$WORK/clean.log" <<'LOG'
Renderer policy: mode=software-no-dri flatpak=true dri-accessible=false backend=libmpv-software hwdec=no render-api=sw gsk-renderer=cairo
Software renderer: backend=libmpv-software format=bgr0 scene-renderer=cairo
Launch request: 1 item(s), 0 playlist(s), 0 subtitle(s)
LOG
run_case "clean session log passes" "$WORK/clean.log" 0 0 0

cat >"$WORK/notice-only.log" <<'LOG'
Renderer policy: mode=software-no-dri flatpak=true dri-accessible=false backend=libmpv-software hwdec=no render-api=sw gsk-renderer=cairo
okp-decoder: notice kind=missing-codec
LOG
run_case "runtime notice only passes with notice count recorded" "$WORK/notice-only.log" 0 1 0

cat >"$WORK/fatal-eof.log" <<'LOG'
Renderer policy: mode=software-no-dri flatpak=true dri-accessible=false backend=libmpv-software hwdec=no render-api=sw gsk-renderer=cairo
okp-decoder: fatal source=endfile-eof kind=missing-codec
LOG
run_case "injected fatal EOF marker fails with exit 3" "$WORK/fatal-eof.log" 3 0 1 \
  "Fatal decoder marker detected"

cat >"$WORK/notice-and-fatal-error.log" <<'LOG'
okp-decoder: notice kind=missing-codec
okp-decoder: fatal source=endfile-error error=-13 kind=missing-codec
LOG
run_case "injected fatal EndFile::Error marker with notice fails with exit 3" \
  "$WORK/notice-and-fatal-error.log" 3 1 1 "Fatal decoder marker detected"

cat >"$WORK/midline-noise.log" <<'LOG'
note: unrelated line mentioning okp-decoder: fatal source=endfile-eof
okp-decoder: fatal_not_a_prefix
LOG
run_case "mid-line text and non-boundary prefixes are ignored" "$WORK/midline-noise.log" 0 0 0

if (( failures > 0 )); then
  echo "$failures decoder marker control checks failed" >&2
  exit 1
fi

echo "Decoder marker self-test passed"
