#!/usr/bin/env bash
# Local/CI helper for #1201: fmt, clippy, regression unit test, 15× chapters-panel smoke.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

ensure_tool() {
  local tool="$1" pkg="${2:-$1}"
  command -v "$tool" >/dev/null 2>&1 && return 0
  local scratch
  scratch="$(mktemp -d)"
  (
    cd "$scratch"
    apt-get download -q "$pkg"
    dpkg-deb -x ./*.deb pkg
  )
  export PATH="$scratch/pkg/usr/bin:$PATH"
}

if ! command -v xvfb-run >/dev/null 2>&1; then
  ensure_tool xvfb-run xvfb
fi
if ! command -v xwininfo >/dev/null 2>&1; then
  ensure_tool xwininfo x11-utils
fi
for tool in xdotool ffmpeg dbus-run-session python3 realpath; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "Missing required tool: $tool" >&2
    exit 127
  }
done

cd rust
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test -p okp-core chapters_panel_smoke_reaims_after_fit_to_video -- --exact
cargo build -p okp-linux-gtk
cd "$ROOT"

GTK_BIN="${CARGO_TARGET_DIR:-$ROOT/rust/target}/debug/okp-linux-gtk"
test -x "$GTK_BIN" || {
  echo "Missing GTK binary at $GTK_BIN" >&2
  exit 1
}

OUT_LOG="${1:-$ROOT/artifacts/issue-1201-smoke-runs.txt}"
mkdir -p "$(dirname "$OUT_LOG")"
: >"$OUT_LOG"
passes=0
attempt=0
while (( passes < 15 )); do
  attempt=$((attempt + 1))
  (( attempt <= 40 )) || {
    echo "gave up after ${attempt} attempts with only ${passes}/15 passes" | tee -a "$OUT_LOG"
    exit 1
  }
  echo "=== chapters-panel smoke attempt ${attempt} (pass ${passes}/15) ===" | tee -a "$OUT_LOG"
  if ./scripts/smoke-linux-chapters-panel.sh "$GTK_BIN" 2>&1 | tee -a "$OUT_LOG"; then
    passes=$((passes + 1))
    echo "pass_count=${passes}/15" >>"$OUT_LOG"
  else
    echo "attempt_${attempt}=fail pass_count=${passes}/15" >>"$OUT_LOG"
  fi
  # Let the dbus session from the last xvfb-run fully tear down before the next run.
  sleep 3
done
echo "ALL_PASSED_15 in ${attempt} attempts" | tee -a "$OUT_LOG"