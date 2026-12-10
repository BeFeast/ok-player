#!/usr/bin/env bash
# Behavioural tests for the AppImage entry point rust/packaging/linux/AppRun (issue #1084).
#
# The entry point must find and exec the player under any PATH a launcher hands it, including
# one with no coreutils at all, and must keep the arguments and the usr/bin PATH prefix the
# player relies on. Each launch below runs under `env -i` with PATH pointing at an empty
# directory. The negative control runs the generic Velopack 1.2.0 AppRun (which needs
# readlink, dirname, grep, head, cut and sed from PATH) the same way and shows it fails, so the
# test proves the restricted PATH really removes those tools.
#
# Runs on any Linux host with /bin/sh. No network, no container, no compiler.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
APPRUN="$ROOT/rust/packaging/linux/AppRun"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
failures=0
fail() { echo "FAIL: $*" >&2; failures=$((failures + 1)); }
pass() { echo "ok: $*"; }

appdir="$work/app dir/squashfs-root"
mkdir -p "$appdir/usr/bin" "$work/empty"
install -m755 "$APPRUN" "$appdir/AppRun"
printf '[Desktop Entry]\nExec=ok-player\n' >"$appdir/com.befeast.okplayer.desktop"
# The fake player reports how it was started; it only uses built-ins, like the PATH it gets.
cat >"$appdir/usr/bin/ok-player" <<'PLAYER'
#!/bin/sh
printf 'argc=%s\n' "$#"
for arg in "$@"; do printf 'arg=[%s]\n' "$arg"; done
printf 'path=%s\n' "$PATH"
PLAYER
chmod 755 "$appdir/usr/bin/ok-player"

expect_launch() {
  local label=$1 output=$2
  if [[ "$output" == *"argc=2"* && "$output" == *"arg=[--open-url]"* &&
    "$output" == *"arg=[a b's \"c\"]"* && "$output" == *"path=$appdir/usr/bin/"* ]]; then
    pass "$label"
  else
    fail "$label: $output"
  fi
}

# 1. Extracted tree, absolute path, empty PATH, no APPDIR (smokes against squashfs-root/AppRun).
out="$(env -i PATH="$work/empty" HOME="$work" "$appdir/AppRun" --open-url "a b's \"c\"" 2>&1)" || true
expect_launch "extracted AppRun with an empty PATH" "$out"
[[ "$out" == *"path=$appdir/usr/bin/:$work/empty"* ]] || fail "PATH keeps the caller's entries after usr/bin: $out"

# 2. Relative invocation from inside the tree.
out="$(cd "$appdir" && env -i PATH="$work/empty" HOME="$work" ./AppRun --open-url "a b's \"c\"" 2>&1)" || true
expect_launch "relative ./AppRun" "$out"

# 3. Runtime launch: APPDIR (and APPIMAGE) set as the AppImage runtime sets them, $0 elsewhere.
out="$(env -i PATH="$work/empty" HOME="$work" APPDIR="$appdir" APPIMAGE="$work/OK.AppImage" \
  /bin/sh "$appdir/AppRun" --open-url "a b's \"c\"" 2>&1)" || true
expect_launch "runtime launch with APPDIR" "$out"
[[ "$out" != *"not found"* ]] || fail "runtime launch printed a missing-tool error: $out"

# 4. An empty PATH. (An unset one is replaced by the shell's own default before AppRun runs.)
out="$(env -i PATH= HOME="$work" "$appdir/AppRun" --open-url "a b's \"c\"" 2>&1)" || true
if [[ "$out" == *"arg=[a b's \"c\"]"* && "$out" == *"path=$appdir/usr/bin/" ]]; then
  pass "empty PATH adds no empty (current-directory) entry"
else
  fail "empty PATH: $out"
fi

# 5. A symlink to AppRun still resolves to the real tree when readlink is reachable.
ln -s "$appdir/AppRun" "$work/okp"
out="$(env -i PATH="$work/empty:/usr/bin:/bin" HOME="$work" "$work/okp" --open-url "a b's \"c\"" 2>&1)" || true
expect_launch "symlinked AppRun" "$out"

# 6. An AppRun outside its tree says what it misses instead of failing on an empty exec.
mkdir -p "$work/stray"
install -m755 "$APPRUN" "$work/stray/AppRun"
if out="$(env -i PATH="$work/empty" HOME="$work" "$work/stray/AppRun" 2>&1)"; then
  fail "stray AppRun exited 0: $out"
elif [[ "$out" == *"no usr/bin/ok-player in $work/stray"* ]]; then
  pass "stray AppRun names the missing payload"
else
  fail "stray AppRun: $out"
fi

# Negative control: the generic Velopack AppRun under the same empty PATH.
cat >"$appdir/AppRun.velopack" <<'GENERIC'
#!/bin/sh
HERE="$(dirname "$(readlink -f "${0}")")"
export PATH="${HERE}"/usr/bin/:"${PATH}"
EXEC=$(grep -e '^Exec=.*' "${HERE}"/*.desktop | head -n 1 | cut -d "=" -f 2 | cut -d " " -f 1 | sed 's/\\s/ /g')
exec "${EXEC}" "$@"
GENERIC
chmod 755 "$appdir/AppRun.velopack"
if out="$(env -i PATH="$work/empty" HOME="$work" "$appdir/AppRun.velopack" x 2>&1)" && [[ "$out" == *"argc=1"* ]]; then
  fail "negative control: the generic AppRun launched under an empty PATH, so the test proves nothing"
else
  pass "negative control: the generic Velopack AppRun fails under an empty PATH"
fi

if (( failures )); then
  echo "$failures AppRun test(s) failed" >&2
  exit 1
fi
echo "AppRun tests passed"
