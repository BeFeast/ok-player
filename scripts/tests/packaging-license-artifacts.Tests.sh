#!/usr/bin/env bash
# The licence documents, asked of the package itself rather than of the recipe (issue #757).
#
#   packaging-license-artifacts.Tests.sh LANE...      LANE is appimage or rpm
#
# scripts/check-packaging-licenses.py reads recipes. Here the real packaging script of the lane
# runs in a fixture root and the documents are looked up in the file it wrote, byte for byte.
# The .deb has the same check in linux-package-version.Tests.sh, the Windows package in
# windows-package-licenses.Tests.ps1. What stands in for the slow parts:
#
#   appimage  package-linux-velopack.sh is real. Cargo, the bundled mpv runtime, the host
#             fallback collector and vpk are stubs; the stub vpk packs the AppDir it is given
#             into a file that answers --appimage-extract. So this proves what the script hands
#             to vpk and what its own extraction check accepts, not what Velopack does with it.
#   rpm       package-linux-rpm-source.sh, the spec and rpmbuild are real, Cargo is a stub.
#             %check is left out, and Fedora's directory macros are given on the command line
#             because other distributions do not define them.
#
# Every lane is then packaged again from a damaged recipe, which has to be noticed. A lane whose
# tools are missing fails: name only the lanes the machine can build. No network, no compiler.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
DOCUMENTS=(LICENSE LICENSE.LGPL-3.0 THIRD-PARTY-NOTICES.md)
VERSION=0.11.0-beta.1

(($# > 0)) || { echo "usage: ${0##*/} appimage|rpm..." >&2; exit 64; }

WORK="$(mktemp -d)"
trap 'rm -rf -- "$WORK"' EXIT
export TMPDIR="$WORK"

failures=0
pass() { printf 'PASS %s\n' "$1"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2" >&2; failures=$((failures + 1)); }

program() {
  # program <path>: an executable with the text on stdin.
  mkdir -p -- "$(dirname -- "$1")"
  cat >"$1"
  chmod 755 "$1"
}

new_fixture() {
  # new_fixture <name> <script>...: a root with the documents, the packaging data and the scripts.
  local fixture="$WORK/$1" name
  shift
  mkdir -p "$fixture/scripts" "$fixture/rust/packaging"
  for name in "${DOCUMENTS[@]}"; do cp "$ROOT/$name" "$fixture/"; done
  cp -R "$ROOT/rust/packaging/linux" "$ROOT/rust/packaging/fedora" "$fixture/rust/packaging/"
  for name in "$@"; do cp "$ROOT/scripts/$name" "$fixture/scripts/"; done
  printf '%s' "$fixture"
}

damage() {
  # damage <file> <sed expression>: a control that changed nothing would prove nothing.
  cp "$1" "$WORK/before"
  sed -i -E "$2" "$1"
  ! cmp -s "$1" "$WORK/before" || { fail "control" "nothing matched $2 in ${1##*/}"; return 1; }
}

expect_shipped() {
  # expect_shipped <lane> <fixture>
  local problem
  if ! "package_$1" "$2" >"$WORK/log" 2>&1; then
    fail "$1" "packaging failed: $(tail -n 20 "$WORK/log")"
  elif ! problem="$("documents_$1" "$2" 2>&1)"; then
    fail "$1" "$problem"
  else
    pass "$1: the package carries every licence document"
  fi
}

expect_missing() {
  # expect_missing <lane> <fixture> <what was done> <words the report has to contain>
  # Packaging itself succeeds, so only a look into the package can notice.
  local problem
  if ! "package_$1" "$2" >"$WORK/log" 2>&1; then
    fail "$1 control, $3" "packaging failed: $(tail -n 20 "$WORK/log")"
  elif problem="$("documents_$1" "$2" 2>&1)"; then
    fail "$1 control, $3" "the package was accepted"
  elif [[ "$problem" != *"$4"* ]]; then
    fail "$1 control, $3" "reported something else: $problem"
  else
    pass "$1 control: $3 is noticed"
  fi
}

# --- AppImage --------------------------------------------------------------------------------
new_appimage_fixture() {
  local fixture
  fixture="$(new_fixture "$1" package-linux-velopack.sh stage-license-documents.sh \
    ok-player-scratch.sh linux-bundled-mpv-runtime-policy.sh)"
  mkdir -p "$fixture/mpv-runtime"
  printf 'bundled runtime\n' >"$fixture/mpv-runtime/libmpv.so.2"
  program "$fixture/scripts/linux-bundled-mpv-env.sh" <<'STUB'
okp_use_linux_bundled_mpv() { export OKP_BUNDLED_MPV_RUNTIME_DIR="$ROOT/mpv-runtime"; }
STUB
  program "$fixture/scripts/verify-linux-bundled-mpv.sh" <<<'#!/bin/sh'
  # The packaging checks these against the real policy, so they have the shape it asks for.
  program "$fixture/scripts/collect-linux-appimage-host-fallbacks.sh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$2"/{jack,va,va-wayland}
cd "$2"
for library in jack/libjack.so.0 va/libva.so.2 va/libva-drm.so.2 va/libva-x11.so.2 \
  va-wayland/libva-wayland.so.2; do
  printf '%s\n' "$library" >"$library"
done
sha256sum -- */*.so* >host-fallback.sha256
STUB
  program "$fixture/bin/cargo" <<<'#!/bin/sh'
  program "$fixture/bin/vpk" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
while (($#)); do
  case "$1" in
    --packDir) app_dir="$2" ;;
    --outputDir) output="$2" ;;
  esac
  shift
done
{
  cat <<'RUNTIME'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == --appimage-extract ]]
mkdir squashfs-root
sed '1,/^PAYLOAD$/d' "$0" | tar -xf - -C squashfs-root
exit
PAYLOAD
RUNTIME
  tar -cf - -C "$app_dir" .
} >"$output/packed.AppImage"
chmod 755 "$output/packed.AppImage"
STUB
  program "$fixture/rust/target/release/okp-linux-gtk" <<<'#!/bin/sh'
  program "$fixture/rust/target/release/okp-updater" <<<'#!/bin/sh'
  program "$fixture/rust/target/release/okp-candidate" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
while (($#)); do
  case "$1" in
    --output-dir) output="$2" ;;
    --versioned-appimage) name="$2" ;;
  esac
  shift
done
mv "$output/packed.AppImage" "$output/$name"
STUB
  printf '%s' "$fixture"
}

package_appimage() {
  env -u CARGO_TARGET_DIR -u VPK -u OKP_LINUX_CHANNEL -u OKP_SCRATCH_SESSION \
    PATH="$1/bin:$PATH" OKP_UPDATE_SOURCE_SHA=0000000000000000000000000000000000000000 \
    bash "$1/scripts/package-linux-velopack.sh" "$VERSION"
}

documents_appimage() {
  local name bad=0
  rm -rf -- "$1/extracted"
  mkdir "$1/extracted"
  (cd "$1/extracted" &&
    "$1/artifacts/linux/velopack/OK-Player-$VERSION-x86_64.AppImage" --appimage-extract) || return
  for name in "${DOCUMENTS[@]}"; do
    cmp -- "$ROOT/$name" "$1/extracted/squashfs-root/usr/bin/usr/share/doc/ok-player/$name" || bad=1
  done
  return "$bad"
}

test_appimage() {
  local fixture script=scripts/package-linux-velopack.sh
  expect_shipped appimage "$(new_appimage_fixture appimage)"

  # The staging and the script's own check move together, so the script stays content.
  fixture="$(new_appimage_fixture appimage-moved)"
  damage "$fixture/$script" 's#usr/share/doc/ok-player#usr/share/doc/okplayer#'
  expect_missing appimage "$fixture" "a wrong directory" "ok-player/LICENSE"

  # Lost between staging and packing. The recipe still reads well; its own check has to stop it.
  fixture="$(new_appimage_fixture appimage-lost)"
  damage "$fixture/$script" \
    's#^"\$VPK" pack .*#rm "$PACK_DIR/usr/share/doc/ok-player/LICENSE.LGPL-3.0"\n&#'
  if package_appimage "$fixture" >"$WORK/log" 2>&1; then
    fail "appimage control, a document lost before packing" "the packaging script accepted it"
  elif ! grep -qF "AppImage payload carries no LICENSE.LGPL-3.0" "$WORK/log"; then
    fail "appimage control, a document lost before packing" "$(tail -n 20 "$WORK/log")"
  else
    pass "appimage control: the packaging script refuses a document lost before packing"
  fi
}

# --- rpm -------------------------------------------------------------------------------------
new_rpm_fixture() {
  local fixture
  fixture="$(new_fixture "$1" package-linux-rpm-source.sh linux-package-version.sh \
    ok-player-scratch.sh)"
  program "$fixture/bin/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
  vendor) mkdir -p "${!#}/stub" && : >"${!#}/stub/lib.rs" ;;
  build) mkdir -p rust/target/release && printf '#!/bin/sh\n' >rust/target/release/okp-linux-gtk ;;
  *) echo "unexpected: cargo $*" >&2; exit 1 ;;
esac
STUB
  printf '%s' "$fixture"
}

package_rpm() {
  # The source bundle is made from a commit, so the damaged recipe has to be in one.
  git -C "$1" init -q &&
    git -C "$1" add -A &&
    git -C "$1" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false \
      commit -qm fixture &&
    env -u SOURCE_DATE_EPOCH -u OKP_SCRATCH_SESSION PATH="$1/bin:$PATH" \
      OKP_RPM_UPSTREAM_VERSION="$VERSION" \
      bash "$1/scripts/package-linux-rpm-source.sh" "$1/source" &&
    PATH="$1/bin:$PATH" rpmbuild --rebuild "$1"/source/*.src.rpm --nodeps --nocheck \
      --define "_topdir $1/rpmbuild" \
      --define "_rpmdir $1/packages" \
      --define "debug_package %{nil}" \
      --define "_binary_filedigest_algorithm 8" \
      --define "_licensedir /usr/share/licenses" \
      --define "_docdir /usr/share/doc" \
      --define "_metainfodir /usr/share/metainfo"
}

documents_rpm() {
  local files name path flag sum bad=0
  files="$(rpm --dbpath "$1/rpmdb" -qp --queryformat '[%{FILENAMES} %{FILEFLAGS:fflags} %{FILEDIGESTS}\n]' \
    "$1"/packages/*/ok-player-*.rpm)" || return
  for name in "${DOCUMENTS[@]}"; do
    path="/usr/share/licenses/ok-player/$name" flag=l
    [[ "$name" != THIRD-PARTY-NOTICES.md ]] || path="/usr/share/doc/ok-player/$name" flag=d
    sum="$(sha256sum <"$ROOT/$name")"
    grep -qxF "$path $flag ${sum%% *}" <<<"$files" || {
      echo "no $path with the flag $flag and the text of $name; the package has:"
      grep -F "/$name " <<<"$files" || echo "  no such file"
      bad=1
    }
  done
  return "$bad"
}

test_rpm() {
  local fixture spec=rust/packaging/fedora/ok-player.spec tool
  for tool in rpm rpmbuild git zstd; do
    command -v "$tool" >/dev/null || { fail rpm "$tool is not on PATH"; return; }
  done
  expect_shipped rpm "$(new_rpm_fixture rpm)"

  fixture="$(new_rpm_fixture rpm-dropped)"
  damage "$fixture/$spec" '/LICENSE\.LGPL-3\.0/d'
  expect_missing rpm "$fixture" "a dropped document" "no /usr/share/licenses/ok-player/LICENSE.LGPL-3.0"

  # The name is right and the text is not.
  fixture="$(new_rpm_fixture rpm-wrong-text)"
  damage "$fixture/$spec" 's#^install -Dm0644 LICENSE\.LGPL-3\.0 #install -Dm0644 LICENSE #'
  expect_missing rpm "$fixture" "another text under the name" "the text of LICENSE.LGPL-3.0"
}

for lane in "$@"; do
  case "$lane" in
    appimage | rpm) "test_$lane" ;;
    *) echo "unknown lane: $lane" >&2; exit 64 ;;
  esac
done

if ((failures > 0)); then
  printf '%s packaged licence check(s) failed\n' "$failures" >&2
  exit 1
fi
echo "Packaged licence documents verified: $*"
