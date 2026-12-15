#!/usr/bin/env bash
# Behaviour of wait-for-x11-painted-window.sh (#1217) against scripted captures.
#
# Only a first paint that arrives late may recover. A window that stays blank, a
# process that exits first, a failed or unreadable capture and a ready marker that
# never appears must all fail, with the first and last samples kept.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
HELPER="$ROOT/scripts/wait-for-x11-painted-window.sh"
SMOKE="$ROOT/scripts/smoke-linux-chrome-icons.sh"
TEST_ROOT="$(mktemp -d)"
holder_pid=""
cleanup() {
  [[ -n "$holder_pid" ]] && kill "$holder_pid" 2>/dev/null || true
  rm -rf "$TEST_ROOT"
}
trap cleanup EXIT

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

# Fake ImageMagick. `import` writes the next frame of the scenario's script into
# the output file; each frame is "<colours> <signature>" or the word "fail".
# `identify` prints what the frame file holds, or "garbage" for an unreadable one.
BIN="$TEST_ROOT/bin"
mkdir -p "$BIN"
cat >"$BIN/import" <<'EOF'
#!/usr/bin/env bash
out="${@: -1}"
count=$(( $(cat "$FAKE_STATE/count" 2>/dev/null || echo 0) + 1 ))
printf '%s\n' "$count" >"$FAKE_STATE/count"
frame="$(sed -n "${count}p" "$FAKE_STATE/frames")"
[[ -n "$frame" ]] || frame="$(tail -n 1 "$FAKE_STATE/frames")"
if [[ "$frame" == fail ]]; then
  echo "import: unable to read X window image" >&2
  exit 1
fi
printf '%s\n' "$frame" >"$out"
EOF
cat >"$BIN/identify" <<'EOF'
#!/usr/bin/env bash
file="${@: -1}"
content="$(cat "$file")"
if [[ "$content" == unreadable ]]; then
  echo "identify: improper image header" >&2
  exit 1
fi
printf '%s\n' "$content"
EOF
chmod +x "$BIN/import" "$BIN/identify"

# A process standing in for the player.
sleep 600 &
holder_pid=$!

run_case() {
  local name="$1" pid="$2"
  shift 2
  local dir="$TEST_ROOT/$name"
  mkdir -p "$dir/state"
  cat >"$dir/state/frames"
  set +e
  PATH="$BIN:$PATH" FAKE_STATE="$dir/state" \
    OKP_PAINT_WAIT_DEADLINE="${DEADLINE:-3}" OKP_PAINT_WAIT_INTERVAL=0.02 \
    "$HELPER" "$pid" 0x400001 "$dir/settings.png" "$dir/paint.txt" "$@" \
    >"$dir/stdout" 2>"$dir/stderr"
  CASE_STATUS=$?
  set -e
  CASE_DIR="$dir"
}

captures() { cat "$CASE_DIR/state/count" 2>/dev/null || echo 0; }

# 1. Delayed first paint: blank frames, then the page. Recovers on the first pair
#    of identical painted samples and keeps the blank first sample for the record.
run_case delayed "$holder_pid" <<'EOF'
1 aaaa
1 aaaa
1 aaaa
485 bbbb
485 bbbb
EOF
(( CASE_STATUS == 0 )) || fail "delayed paint did not recover: $(cat "$CASE_DIR/stderr")"
[[ "$(cat "$CASE_DIR/settings.png")" == "485 bbbb" ]] || fail 'delayed paint kept the wrong frame'
[[ "$(cat "$CASE_DIR/settings-first.png")" == "1 aaaa" ]] || fail 'delayed paint lost the first sample'
grep -qx 'status=painted' "$CASE_DIR/paint.txt" || fail 'delayed paint did not record status=painted'
grep -qx 'samples=5' "$CASE_DIR/paint.txt" || fail 'delayed paint did not settle on the fifth sample'
grep -qx 'first_sample_colours=1' "$CASE_DIR/paint.txt" || fail 'delayed paint did not record the blank first sample'
[[ ! -e "$CASE_DIR/settings-sample.png" ]] || fail 'delayed paint left its working sample behind'

# 2. A painted frame that is still changing is not accepted until it settles.
run_case settling "$holder_pid" <<'EOF'
300 cccc
480 dddd
485 eeee
485 eeee
EOF
(( CASE_STATUS == 0 )) || fail "a settling frame did not recover: $(cat "$CASE_DIR/stderr")"
[[ "$(cat "$CASE_DIR/settings.png")" == "485 eeee" ]] || fail 'a settling frame was accepted before it settled'

# 3. Blank, painted once, blank again: the painted streak resets on a blank frame.
run_case flicker "$holder_pid" <<'EOF'
485 ffff
1 aaaa
485 ffff
485 ffff
EOF
(( CASE_STATUS == 0 )) || fail "flicker case did not recover: $(cat "$CASE_DIR/stderr")"
grep -qx 'samples=4' "$CASE_DIR/paint.txt" || fail 'a blank frame between two painted ones counted as settled'

# 4. Permanently blank: fails at the deadline, with first and last samples kept.
DEADLINE=1 run_case blank "$holder_pid" <<'EOF'
1 aaaa
EOF
(( CASE_STATUS == 1 )) || fail "a permanently blank window passed (status $CASE_STATUS)"
grep -q 'still at most 16 colours after 1s' "$CASE_DIR/stderr" || fail "blank failure reason: $(cat "$CASE_DIR/stderr")"
[[ -f "$CASE_DIR/settings-first.png" && -f "$CASE_DIR/settings-last.png" ]] || fail 'blank failure did not keep first and last samples'
[[ ! -e "$CASE_DIR/settings.png" ]] || fail 'blank failure produced an accepted capture'
(( $(captures) > 2 )) || fail 'blank window was not resampled before the deadline'

# 5. Early exit: the player is gone before it painted. No capture is attempted.
sh -c 'exit 0' &
gone_pid=$!
wait "$gone_pid"
run_case early-exit "$gone_pid" <<'EOF'
485 bbbb
EOF
(( CASE_STATUS == 1 )) || fail "an exited process passed (status $CASE_STATUS)"
grep -q "process $gone_pid exited before the window painted" "$CASE_DIR/stderr" || fail "early-exit reason: $(cat "$CASE_DIR/stderr")"
(( $(captures) == 0 )) || fail 'a capture was taken of an exited process'

# 6. A failed capture fails at once instead of being retried as if blank.
run_case capture-failure "$holder_pid" <<'EOF'
1 aaaa
fail
485 bbbb
485 bbbb
EOF
(( CASE_STATUS == 1 )) || fail "a failed capture passed (status $CASE_STATUS)"
grep -q 'capturing window 0x400001 failed' "$CASE_DIR/stderr" || fail "capture-failure reason: $(cat "$CASE_DIR/stderr")"
grep -q '^capture_error=import: unable to read X window image' "$CASE_DIR/paint.txt" || fail 'capture failure did not record the import error'
(( $(captures) == 2 )) || fail 'capture failure was retried'
[[ "$(cat "$CASE_DIR/settings-first.png")" == "1 aaaa" ]] || fail 'capture failure lost the first sample'

# 7. An unreadable capture fails too.
run_case unreadable "$holder_pid" <<'EOF'
unreadable
EOF
(( CASE_STATUS == 1 )) || fail "an unreadable capture passed (status $CASE_STATUS)"
grep -q 'could not be read' "$CASE_DIR/stderr" || fail "unreadable reason: $(cat "$CASE_DIR/stderr")"

# 8. Ready marker: nothing is captured until the shell reports the page, and a
#    marker that never arrives fails with its own reason.
log="$TEST_ROOT/app.log"
printf 'interaction: chrome-icon-theme name=X count=1\n' >"$log"
marker='^interaction: settings-geometry part=window seq=[0-9]+ page=integration '
DEADLINE=1 run_case never-ready "$holder_pid" "$log" "$marker" <<'EOF'
485 bbbb
EOF
(( CASE_STATUS == 1 )) || fail "a missing ready marker passed (status $CASE_STATUS)"
grep -q 'no line matching the ready marker' "$CASE_DIR/stderr" || fail "never-ready reason: $(cat "$CASE_DIR/stderr")"
(( $(captures) == 0 )) || fail 'a capture was taken before the ready marker'

printf 'interaction: settings-geometry part=window seq=1 page=general w=640 h=480\n' >>"$log"
DEADLINE=1 run_case wrong-page "$holder_pid" "$log" "$marker" <<'EOF'
485 bbbb
EOF
(( CASE_STATUS == 1 && $(captures) == 0 )) || fail 'another page satisfied the Integration ready marker'

( sleep 0.3
  printf 'interaction: settings-geometry part=window seq=2 page=integration w=640 h=480 work-area-h=1000 overflow=0\n' >>"$log" ) &
run_case ready-later "$holder_pid" "$log" "$marker" <<'EOF'
1 aaaa
485 bbbb
485 bbbb
EOF
(( CASE_STATUS == 0 )) || fail "ready marker case did not recover: $(cat "$CASE_DIR/stderr")"
grep -q '^ready_after_ms=' "$CASE_DIR/paint.txt" || fail 'ready marker time was not recorded'

# 9. The smoke uses the bounded wait and no longer samples once after a sleep.
grep -Fq 'scripts/wait-for-x11-painted-window.sh' "$SMOKE" || fail 'the chrome-icon smoke does not wait for a painted frame'
grep -Fq 'page=integration' "$SMOKE" || fail 'the chrome-icon smoke does not wait for the Integration page'
! grep -Eq '^[[:space:]]*sleep 4$' "$SMOKE" || fail 'the chrome-icon smoke still sleeps a fixed four seconds'
grep -Fq '(( colours > 16 ))' "$SMOKE" || fail 'the chrome-icon smoke lost its >16 colour threshold'
grep -Fq 'for theme in OkpHostileTheme OkpStrippedTheme; do' "$SMOKE" || fail 'the chrome-icon smoke no longer runs both themes'

echo 'x11-painted-window-wait tests passed'
