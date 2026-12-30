#!/usr/bin/env bash
# The heavy commands of "Rust workspace (Linux)", the same in its container and in the
# build queue. The caller provides the toolchain and the system packages.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../rust"

case "${1:-}" in
  clippy)
    cargo clippy --workspace --all-targets -- -D warnings
    # The library of the Windows app has no engine. The workspace is built with one, so code
    # that needs it compiles above and is missing there.
    cargo check --locked -p okp-ffi
    ;;
  tests)
    # Everything except real_mpv_local_handoff: that one binary plays real files for a
    # third of the test time and runs in "Linux packaging and playback". The list comes from Cargo, so a
    # new test target is included without an edit here.
    targets="$(cargo metadata --locked --no-deps --format-version 1 |
      jq -r '.packages[].targets[] | select(.kind == ["test"]) | .name')"
    grep -qx real_mpv_local_handoff <<<"$targets"
    mapfile -t tests < <(grep -vx real_mpv_local_handoff <<<"$targets")
    cargo test --workspace --lib --bins "${tests[@]/#/--test=}"
    cargo test --workspace --doc
    ;;
  *)
    echo "usage: ci-rust-check.sh clippy|tests" >&2
    exit 64
    ;;
esac
