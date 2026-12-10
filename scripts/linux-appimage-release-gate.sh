#!/usr/bin/env bash
# Linux AppImage release gate: every Linux release smoke against one built AppImage, in a
# clean Debian 13 container that has only the package's documented host dependencies plus
# the test tools. One command, one verdict:
#
#   scripts/linux-appimage-release-gate.sh <AppImage> <evidence-dir>
#
# What it proves, in order (each step's verdict is a line in <evidence-dir>/summary.txt):
#   1. ldd: with only the .deb `Depends` installed (nothing else yet), neither the player nor
#      the bundled libmpv misses a library; again with the test tools; no distro mpv/libmpv;
#   2. payload: the file is an AppImage whose payload carries the bundled libmpv, the updater,
#      the licence documents and the PATH-independent AppRun (#1084);
#   3. session smokes: the CI Linux smokes, each launched through the extracted AppImage's
#      own AppRun, so the release binary, the bundled libmpv and the entry point are what run.
#      Open URL, replay cache and Save video run the player with a PATH of a single folder;
#   4. launch: scripts/smoke-linux-appimage.sh runs the AppImage file itself (runtime, AppRun,
#      headless sway, own D-Bus) OKP_GATE_LAUNCH_RUNS times (default 10), all must pass.
#
# Exit status: 0 only when every line in summary.txt passed. The container image is pinned by
# digest (OKP_GATE_DEBIAN_IMAGE overrides it); this checkout's scripts/ run against the
# AppImage, so check out the AppImage's source SHA for a release verdict.
#
# Needs docker or podman. Run it through the build queue, not on a workstation that is in use.
# docs/linux-appimage.md §Release gate has the full procedure.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
DEFAULT_IMAGE=debian@sha256:3cda3ca472ce45507a5109c6a3907093e24d9ae67d55954c9a07a45665dafba2
DEFAULT_SMOKES="resume-after-eof auto-advance recents-shelf chapters-panel lyrics-session \
lyrics-lookup screenshots-session media-info-session open-url-session replay-cache-session \
clip-export-session save-video-session"

if [[ "${1:-}" == --inner ]]; then
  # In the container, as root. /src = this checkout (read-only), /image = the AppImage's
  # folder (read-only), /out = evidence.
  set -euo pipefail
  export DEBIAN_FRONTEND=noninteractive
  image_name=$2
  out=/out
  summary=$out/summary.txt
  : >"$summary"
  verdict() { echo "$*" | tee -a "$summary"; }
  {
    echo "image=$OKP_GATE_DEBIAN_IMAGE"
    echo "debian_version=$(cat /etc/debian_version)"
    echo "appimage=$image_name"
    echo "appimage_sha256=$(sha256sum "/image/$image_name" | cut -d' ' -f1)"
    echo "gate_source=$OKP_GATE_SOURCE"
  } >"$out/environment.txt"
  apt-get update -qq
  depends="$(sed -n 's/^Depends: //p' /src/scripts/package-linux-deb.sh)"
  [[ -n "$depends" ]] || { verdict "setup FAIL: no Depends line in package-linux-deb.sh"; exit 1; }
  apt-get satisfy -y -qq --no-install-recommends "$depends" >/dev/null
  # Nothing else is installed until the depends-only ldd check below has run.
  dpkg-query -W -f '${Package} ${Version}\n' >"$out/packages-depends-only.txt"
  groupadd -g "$HOST_GID" okp 2>/dev/null || true
  useradd -m -u "$HOST_UID" -g "$HOST_GID" -s /bin/bash okp
  chown okp "$out"
  as_okp() { runuser -u okp -- env HOME=/home/okp "$@"; }
  work=/home/okp/gate
  as_okp mkdir -p "$work"
  as_okp cp "/image/$image_name" "$work/ok-player.AppImage"
  as_okp chmod +x "$work/ok-player.AppImage"
  (cd "$work" && as_okp ./ok-player.AppImage --appimage-extract >/dev/null)
  root=$work/squashfs-root

  # 1. Libraries, first with the package's Depends only (nothing else installed yet), then
  #    again with the test tools.
  ldd_check() {
    local label=$1 report="$out/ldd-$1.txt"
    : >"$report"
    for bin in "$root/usr/bin/ok-player" "$root/usr/bin/libmpv.so.2"; do
      echo "== ${bin#"$root"/}" >>"$report"
      (cd "$root/usr/bin" && LD_LIBRARY_PATH="$root/usr/bin" ldd "$bin") >>"$report" 2>&1 || true
    done
    if grep -q 'not found' "$report"; then
      verdict "ldd-$label FAIL: $(grep 'not found' "$report" | awk '{print $1}' | sort -u | tr '\n' ' ')"
    else
      verdict "ldd-$label PASS"
    fi
  }
  ldd_check depends-only

  # 2. Payload.
  apt-get install -y -qq --no-install-recommends file >/dev/null
  payload_ok=PASS
  {
    file "/image/$image_name"
    printf 'magic: '; head -c 11 "/image/$image_name" | tail -c 3 | od -An -c
    ls -la "$root" "$root/usr/bin"
  } >"$out/payload.txt" 2>&1
  [[ "$(head -c 11 "/image/$image_name" | tail -c 3 | od -An -tx1 | tr -d ' \n')" == 414902 ]] ||
    { echo "missing AppImage type 2 magic" >>"$out/payload.txt"; payload_ok=FAIL; }
  for f in usr/bin/ok-player usr/bin/libmpv.so.2 usr/bin/okp-updater \
    usr/bin/usr/share/doc/ok-player/LICENSE usr/bin/usr/share/doc/ok-player/LICENSE.LGPL-3.0 \
    usr/bin/usr/share/doc/ok-player/THIRD-PARTY-NOTICES.md; do
    [[ -s "$root/$f" ]] || { echo "payload misses $f" >>"$out/payload.txt"; payload_ok=FAIL; }
  done
  [[ -x "$root/AppRun" && "$(<"$root/AppRun")" == "$(</src/rust/packaging/linux/AppRun)" ]] ||
    { echo "AppRun is not rust/packaging/linux/AppRun" >>"$out/payload.txt"; payload_ok=FAIL; }
  verdict "payload $payload_ok"

  # Test tools only: no mpv or libmpv from Debian, the bundled engine has to be the one used.
  apt-get install -y -qq --no-install-recommends libadwaita-1-0 libgl1-mesa-dri libegl-mesa0 \
    libglx-mesa0 python3 gcc libc6-dev ffmpeg imagemagick procps dbus dbus-x11 xvfb xauth xfwm4 \
    xdotool x11-utils x11-xserver-utils libglib2.0-bin jq sway grim fonts-dejavu-core >/dev/null
  ldd_check with-test-tools
  if dpkg -l | grep -E '^ii +(libmpv[0-9]*|mpv) ' >"$out/distro-mpv.txt"; then
    verdict "no-distro-libmpv FAIL: $(awk '{print $2}' "$out/distro-mpv.txt" | tr '\n' ' ')"
  else
    verdict "no-distro-libmpv PASS"
  fi

  # 3. Session smokes through the AppImage's own entry point.
  for smoke in $OKP_GATE_SMOKES; do
    started=$(date +%s)
    if as_okp timeout 900 "/src/scripts/smoke-linux-$smoke.sh" "$root/AppRun" "$out/$smoke" \
      >"$out/$smoke.log" 2>&1; then result=PASS; else result="FAIL rc=$?"; fi
    verdict "smoke $smoke $result $(( $(date +%s) - started ))s"
  done

  # 4. The AppImage file itself, repeatedly.
  as_okp ffmpeg -hide_banner -loglevel error -y -f lavfi -i 'testsrc2=s=1280x720:r=30:d=40' \
    -f lavfi -i 'sine=frequency=440:duration=40' -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
    -c:a aac -shortest "$work/launch.mkv"
  for (( run=1; run<=OKP_GATE_LAUNCH_RUNS; run++ )); do
    started=$(date +%s)
    if as_okp timeout 300 /src/scripts/smoke-linux-appimage.sh "$work/ok-player.AppImage" \
      "$work/launch.mkv" "$out/launch-$run" >"$out/launch-$run.log" 2>&1; then
      result=PASS
    else
      result="FAIL rc=$?"
    fi
    verdict "launch run=$run $result $(( $(date +%s) - started ))s | $(tail -1 "$out/launch-$run.log")"
  done
  # Negative control: with playback paused the surface never renders a new position, so the
  # launch smoke has to fail on its frame check. A pass here means the check proves nothing.
  started=$(date +%s)
  if as_okp OKP_SMOKE_CONTROL=paused timeout 300 /src/scripts/smoke-linux-appimage.sh \
    "$work/ok-player.AppImage" "$work/launch.mkv" "$out/launch-control-paused" \
    >"$out/launch-control-paused.log" 2>&1; then
    result="FAIL: the paused control passed"
  elif grep -q '^control: playback paused' "$out/launch-control-paused.log" &&
    grep -q '^Expected video frames on the GTK surface' "$out/launch-control-paused.log"; then
    result=PASS
  else
    result="FAIL: the paused control failed before its frame check"
  fi
  verdict "launch-negative-control $result $(( $(date +%s) - started ))s | $(tail -1 "$out/launch-control-paused.log")"

  chown -R "$HOST_UID:$HOST_GID" "$out"
  rm -rf "$work"
  if grep -q ' FAIL' "$summary"; then exit 1; fi
  exit 0
fi

appimage="$(realpath "${1:?usage: linux-appimage-release-gate.sh <AppImage> <evidence-dir>}")"
evidence="$(realpath -m "${2:?usage: linux-appimage-release-gate.sh <AppImage> <evidence-dir>}")"
[[ -f "$appimage" ]] || { echo "No AppImage at $appimage" >&2; exit 2; }
mkdir -p "$evidence"
if [[ -n "$(ls -A "$evidence")" ]]; then
  echo "Evidence directory $evidence is not empty" >&2
  exit 2
fi
if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  runtime=docker
elif command -v podman >/dev/null 2>&1 && podman info >/dev/null 2>&1; then
  runtime=podman
else
  echo "Missing usable container runtime: docker or podman" >&2
  exit 127
fi
image="${OKP_GATE_DEBIAN_IMAGE:-$DEFAULT_IMAGE}"
source_sha="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
echo "Release gate: $(basename "$appimage") in $image (scripts from $source_sha)"
set +e
"$runtime" run --rm --shm-size 1g \
  --mount "type=bind,src=$ROOT,dst=/src,readonly" \
  --mount "type=bind,src=$(dirname "$appimage"),dst=/image,readonly" \
  --mount "type=bind,src=$evidence,dst=/out" \
  -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
  -e OKP_GATE_DEBIAN_IMAGE="$image" -e OKP_GATE_SOURCE="$source_sha" \
  -e OKP_GATE_SMOKES="${OKP_GATE_SMOKES:-$DEFAULT_SMOKES}" \
  -e OKP_GATE_LAUNCH_RUNS="${OKP_GATE_LAUNCH_RUNS:-10}" \
  "$image" bash /src/scripts/linux-appimage-release-gate.sh --inner "$(basename "$appimage")"
status=$?
set -e
echo "--- $evidence/summary.txt"
cat "$evidence/summary.txt" 2>/dev/null || echo "(no summary: the gate did not get that far)"
if (( status == 0 )); then echo "Release gate PASSED"; else echo "Release gate FAILED (exit $status)"; fi
exit "$status"
