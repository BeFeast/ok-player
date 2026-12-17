#!/usr/bin/env bash
# Behavioural coverage for the post-build ownership handoff (#668 follow-up).
# The old unconditional chown remapped rootless-podman outputs onto a
# subordinate uid; the fix decides by observing the bind-mount owner. Both
# branches are executed here without any container BUILD - the rootless-mapped
# case just needs the current user mapped to uid 0 in a user namespace:
# `unshare -Ur` where unprivileged userns are allowed, `podman unshare`
# (setuid newuidmap helpers) where they are not (e.g. hosted Ubuntu runners).
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPT="$ROOT/scripts/container-fixup-ownership.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $1" >&2; exit 1; }

MAPPED_ROOT=""
if command -v unshare >/dev/null 2>&1 && unshare -Ur true 2>/dev/null; then
  MAPPED_ROOT="unshare -Ur"
elif command -v podman >/dev/null 2>&1 && podman unshare true 2>/dev/null; then
  MAPPED_ROOT="podman unshare"
fi
as_mapped_root() { $MAPPED_ROOT "$@"; }

mkdir -p "$tmp/ws/out"
touch "$tmp/ws/out/artifact"

if [[ -n "$MAPPED_ROOT" ]]; then
  # --- rootless-mapped branch: workspace owner appears as uid 0 -------------
  out="$(as_mapped_root bash -c '"$1" "$2/ws" "$2/ws/out"' _ "$SCRIPT" "$tmp" 2>&1)" \
    || fail "rootless branch exited non-zero: $out"
  grep -q "skipping chown" <<<"$out" || fail "rootless branch did not skip the chown: $out"
  [ -O "$tmp/ws/out/artifact" ] || fail "rootless branch changed ownership away from the invoking user"

  # The regression direction: the OLD behaviour (unconditional chown to a passed
  # host uid) breaks exactly here - prove the environment would catch it.
  bad="$(as_mapped_root bash -c 'chown -R 1000:1000 "$1/ws/out" 2>&1 && stat -c %u "$1/ws/out/artifact"' _ "$tmp")"
  if [ "$bad" = "1000" ]; then
    [ -O "$tmp/ws/out/artifact" ] && fail "environment cannot represent the subuid remap; test is not probative"
    as_mapped_root chown -R 0:0 "$tmp/ws/out"   # restore: mapped root = real user
  fi
  [ -O "$tmp/ws/out/artifact" ] || fail "could not restore ownership after the negative control"
else
  echo "note: skipping rootless-mapped branch (no unshare -Ur or podman unshare)"
fi

# --- rootful branch: workspace owner is a real non-zero uid ------------------
out="$("$SCRIPT" "$tmp/ws" "$tmp/ws/out" 2>&1)" || fail "rootful branch exited non-zero: $out"
grep -q "chowned to $(id -u):$(id -g)" <<<"$out" || fail "rootful branch did not chown to the workspace owner: $out"
[ -O "$tmp/ws/out/artifact" ] || fail "rootful branch left wrong ownership"

# --- guard rails -------------------------------------------------------------
"$SCRIPT" "$tmp/ws" >/dev/null 2>&1 && fail "script accepted a call without output paths"

# --- rootful branch: container-created parent dirs (#1262) -------------------
can_simulate_rootful_container_tree() {
  command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null
}

if can_simulate_rootful_container_tree; then
  reg="$(mktemp -d)"
  mkdir -p "$reg/ws"
  # No artifacts/ or rust/target/ beforehand — container created the full tree as root.
  sudo -n mkdir -p \
    "$reg/ws/artifacts/linux/velopack" \
    "$reg/ws/rust/target/portable/release"
  sudo -n touch \
    "$reg/ws/artifacts/linux/velopack/OK-Player-test.AppImage" \
    "$reg/ws/rust/target/portable/release/okp-linux-gtk"
  sudo -n chown -R 0:0 "$reg/ws/artifacts" "$reg/ws/rust"

  sudo -n "$SCRIPT" "$reg/ws" artifacts/linux rust/target/portable \
    || fail "rootful parent-dir regression exited non-zero"

  for must_own in \
    "$reg/ws/artifacts" \
    "$reg/ws/rust" \
    "$reg/ws/rust/target" \
    "$reg/ws/artifacts/linux/velopack/OK-Player-test.AppImage"
  do
    [ -O "$must_own" ] || fail "rootful parent-dir regression: not owned by invoking user: $must_own"
  done

  # Host cleanup paths (e.g. rsync --delete) need writable parents.
  rm -rf "$reg/ws/artifacts/linux/velopack"
  rsync -a --delete "$reg/ws/artifacts/linux/" "$reg/ws/artifacts/linux/" \
    || fail "rootful parent-dir regression: rsync --delete on artifacts/linux failed"
  touch "$reg/ws/artifacts/.host-write-test" \
    || fail "rootful parent-dir regression: cannot create under artifacts/"

  rm -rf "$reg"
  echo "ok: rootful regression fixes container-created ancestors (#1262)"
else
  echo "note: skipping rootful parent-dir regression (passwordless sudo unavailable)"
fi

# --- symlink ancestor is rejected --------------------------------------------
sym="$(mktemp -d)"
mkdir -p "$sym/ws/real/out"
ln -s real "$sym/ws/link"
touch "$sym/ws/real/out/artifact"
if "$SCRIPT" "$sym/ws" link/out 2>/dev/null; then
  fail "script chowned through a symlink ancestor"
fi
rm -rf "$sym"

if [[ -n "$MAPPED_ROOT" ]]; then
  echo "ok: ownership handoff skips under rootless mapping ($MAPPED_ROOT), chowns under rootful, negative control proves the old behaviour breaks"
else
  echo "ok: ownership handoff chowns under rootful (rootless branch skipped on this host)"
fi
