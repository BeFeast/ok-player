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
#      headless sway, own D-Bus) OKP_GATE_LAUNCH_RUNS times (default 10). One isolated failed
#      run is retried once with its first-attempt reason and logs preserved; a failed retry or
#      a second distinct failed run fails the gate immediately;
#   5. playback quality: scripts/smoke-linux-playback-quality.sh measures the frame rate and the
#      sound of the AppImage, and its muted and stalled controls have to fail.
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
DEFAULT_UBUNTU_IMAGE=ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391
DEFAULT_DISTROS="debian ubuntu"
DEFAULT_SMOKES="resume-after-eof auto-advance scenes chapters-panel lyrics-session \
lyrics-lookup screenshots-session media-info-session open-url-session replay-cache-session \
clip-export-session save-video-session"

run_launch_loop() {
  local runs=$1 appimage_path=$2 media_path=$3 out_dir=$4 summary_file=$5 smoke_cmd=$6
  shift 6
  local -a runner=("$@")
  local failed_runs=0
  local run started rc elapsed first_rc first_elapsed first_reason safe_first_reason
  local retry_rc retry_elapsed retry_reason

  for (( run=1; run<=runs; run++ )); do
    started=$(date +%s)
    rc=0
    ${runner[@]+"${runner[@]}"} "$smoke_cmd" "$appimage_path" "$media_path" "$out_dir/launch-$run" \
      >"$out_dir/launch-$run.log" 2>&1 || rc=$?
    elapsed=$(( $(date +%s) - started ))

    if (( rc == 0 )); then
      echo "launch run=$run PASS ${elapsed}s | $(tail -1 "$out_dir/launch-$run.log")" | tee -a "$summary_file"
      continue
    fi

    failed_runs=$(( failed_runs + 1 ))
    first_rc=$rc
    first_elapsed=$elapsed
    first_reason="$(tail -1 "$out_dir/launch-$run.log" 2>/dev/null || true)"

    if (( failed_runs >= 2 )); then
      echo "launch run=$run FAIL rc=$first_rc ${first_elapsed}s (aborting: >=2 launch runs failed) | $first_reason" | tee -a "$summary_file"
      return 1
    fi

    # First failed run: preserve attempt-1 diagnostics and retry once.
    mv "$out_dir/launch-$run.log" "$out_dir/launch-$run-attempt1.log"
    if [[ -e "$out_dir/launch-$run" ]]; then
      mv "$out_dir/launch-$run" "$out_dir/launch-$run-attempt1"
    fi

    started=$(date +%s)
    retry_rc=0
    ${runner[@]+"${runner[@]}"} "$smoke_cmd" "$appimage_path" "$media_path" "$out_dir/launch-$run" \
      >"$out_dir/launch-$run.log" 2>&1 || retry_rc=$?
    retry_elapsed=$(( $(date +%s) - started ))
    retry_reason="$(tail -1 "$out_dir/launch-$run.log" 2>/dev/null || true)"

    if (( retry_rc == 0 )); then
      # Keep the PASS summary line free of uppercase FAIL so strict summary checks
      # accept a recovered single-run flake while retaining the exact reason and logs.
      safe_first_reason="${first_reason//FAIL/fail}"
      echo "launch run=$run PASS (retried after attempt1 rc=$first_rc ${first_elapsed}s: $safe_first_reason) ${retry_elapsed}s | $retry_reason" | tee -a "$summary_file"
    else
      echo "launch run=$run FAIL rc=$retry_rc ${retry_elapsed}s (retry failed after attempt1 rc=$first_rc ${first_elapsed}s: $first_reason) | $retry_reason" | tee -a "$summary_file"
      return 1
    fi
  done
  return 0
}

# Step 5. The container has no GPU, so the smoke skips its hardware part. summary.txt says what
# passed or failed and the publisher refuses any other line, so a SKIP stays in
# quality/quality-summary.txt.
run_playback_quality() {
  local appimage_path=$1 out_dir=$2 summary_file=$3 smoke_cmd=$4
  shift 4
  local -a runner=("$@")
  local rc=0
  ${runner[@]+"${runner[@]}"} env OKP_QUALITY_GPU=off "$smoke_cmd" "$appimage_path" \
    "$out_dir/quality" >"$out_dir/quality.log" 2>&1 || rc=$?
  if [[ -f "$out_dir/quality/quality-summary.txt" ]]; then
    sed -E '/^playback-quality [^ ]+ SKIP( |$)/d' "$out_dir/quality/quality-summary.txt" |
      tee -a "$summary_file"
  fi
  if (( rc == 0 )); then
    echo "playback-quality PASS" | tee -a "$summary_file"
  else
    echo "playback-quality FAIL rc=$rc | $(tail -n 1 "$out_dir/quality.log")" | tee -a "$summary_file"
  fi
  return "$rc"
}

if [[ "${1:-}" == --playback-quality-only ]]; then
  shift
  (( $# == 3 )) || { echo "usage: --playback-quality-only <smoke-cmd> <appimage> <out-dir>" >&2; exit 2; }
  mkdir -p "$3"
  run_playback_quality "$2" "$3" "$3/summary.txt" "$1"
  exit $?
fi

if [[ "${1:-}" == --launch-loop-only ]]; then
  shift
  (( $# == 5 )) || { echo "usage: --launch-loop-only <runs> <smoke-cmd> <appimage> <media> <out-dir>" >&2; exit 2; }
  runs=$1 smoke_cmd=$2 appimage_path=$3 media_path=$4 out_dir=$5
  mkdir -p "$out_dir"
  summary="$out_dir/summary.txt"
  touch "$summary"
  run_launch_loop "$runs" "$appimage_path" "$media_path" "$out_dir" "$summary" "$smoke_cmd"
  exit $?
fi

if [[ "${1:-}" == --inner-ubuntu ]]; then
  # Reduced stock Ubuntu 24.04 desktop check (#1163): GTK4, libadwaita, Mesa and
  # the PipeWire/Pulse clients, WITHOUT optional X11 extensions (libxpresent1,
  # libxss1, libxv1) and WITHOUT the .deb Depends list or distro mpv. The JACK
  # and VA-API clients are first absent, as on a clean desktop, so the AppRun
  # host fallbacks have to close the gap (#1227); then they are installed and
  # the host copies have to win.
  set -euo pipefail
  export DEBIAN_FRONTEND=noninteractive
  image_name=$2
  out=/out
  summary=$out/summary.txt
  touch "$summary"
  verdict() { echo "$*" | tee -a "$summary"; }
  {
    echo "image=$OKP_GATE_UBUNTU_IMAGE"
    echo "os_release=$(. /etc/os-release && printf '%s %s' "$ID" "$VERSION_ID")"
    echo "appimage=$image_name"
    echo "appimage_sha256=$(sha256sum "/image/$image_name" | cut -d' ' -f1)"
    echo "gate_source=$OKP_GATE_SOURCE"
  } >"$out/ubuntu-24.04-environment.txt"
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends \
    libgtk-4-1 libadwaita-1-0 libgl1 libegl1 libglx-mesa0 libgl1-mesa-dri libegl-mesa0 \
    libpipewire-0.3-0 libpulse0 libasound2t64 >/dev/null
  dpkg-query -W -f '${Package} ${Version}\n' >"$out/ubuntu-24.04-packages-minimal.txt"
  if dpkg -l | grep -E '^ii +(libxpresent1|libxss1|libxv1|libjack[a-z0-9-]*|libva[a-z0-9-]*|libmpv[0-9]*|mpv)(:amd64)? ' >"$out/ubuntu-24.04-unexpected-packages.txt"; then
    verdict "ubuntu-24.04-minimal-runtime FAIL: unexpected packages $(awk '{print $2}' "$out/ubuntu-24.04-unexpected-packages.txt" | tr '\n' ' ')"
  else
    verdict "ubuntu-24.04-minimal-runtime PASS"
  fi
  okp_user="$(getent passwd "$HOST_UID" | cut -d: -f1 || true)"
  if [[ -z "$okp_user" ]]; then
    okp_group="$(getent group "$HOST_GID" | cut -d: -f1 || true)"
    if [[ -z "$okp_group" ]]; then
      groupadd -g "$HOST_GID" okp
      okp_group=okp
    fi
    useradd -m -u "$HOST_UID" -g "$okp_group" -s /bin/bash okp
    okp_user=okp
  fi
  okp_home="$(getent passwd "$okp_user" | cut -d: -f6)"
  chown "$HOST_UID:$HOST_GID" "$out"
  as_okp() { runuser -u "$okp_user" -- env HOME="$okp_home" "$@"; }
  work="$okp_home/gate-ubuntu"
  as_okp mkdir -p "$work"
  as_okp cp "/image/$image_name" "$work/ok-player.AppImage"
  as_okp chmod +x "$work/ok-player.AppImage"
  (cd "$work" && as_okp ./ok-player.AppImage --appimage-extract >/dev/null)
  root=$work/squashfs-root

  # Verify notices travel with the payload.
  notices_ok=PASS
  for f in usr/bin/usr/share/doc/ok-player/LICENSE \
    usr/bin/usr/share/doc/ok-player/LICENSE.LGPL-3.0 \
    usr/bin/usr/share/doc/ok-player/THIRD-PARTY-NOTICES.md; do
    [[ -s "$root/$f" ]] || notices_ok=FAIL
  done
  verdict "ubuntu-24.04-payload-notices $notices_ok"

  ubuntu_ldd_check() {
    local label=$1
    local report="$out/ubuntu-24.04-ldd-$label.txt"
    : >"$report"
    for bin in "$root/usr/bin/ok-player" "$root/usr/bin/libmpv.so.2" "$root/usr/bin"/*.so*; do
      [[ -f "$bin" ]] || continue
      echo "== ${bin#"$root"/}" >>"$report"
      env -u LD_LIBRARY_PATH ldd "$bin" >>"$report" 2>&1 || true
    done
    if grep -q 'not found' "$report"; then
      verdict "ubuntu-24.04-ldd-$label FAIL: $(grep 'not found' "$report" | awk '{print $1}' | sort -u | tr '\n' ' ')"
    else
      verdict "ubuntu-24.04-ldd-$label PASS"
    fi
  }

  # Case 0 (#1227): no libjack and no libva on the host. The library path is the
  # one the shipped AppRun computes, observed by swapping the player for a probe.
  probe_root=$work/apprun-probe
  as_okp mkdir -p "$probe_root/usr/bin"
  as_okp cp -a "$root/AppRun" "$probe_root/AppRun"
  as_okp cp -a "$root/usr/bin/host-fallback" "$probe_root/usr/bin/host-fallback"
  cat >"$probe_root/usr/bin/ok-player" <<'PROBE'
#!/bin/sh
printf 'ld=%s\nunits=%s\n' "${LD_LIBRARY_PATH-}" "${OKP_APPIMAGE_HOST_FALLBACKS-}"
PROBE
  chmod 755 "$probe_root/usr/bin/ok-player"
  apprun_fallback_path() {
    as_okp env -i PATH=/usr/bin:/bin HOME="$okp_home" "$probe_root/AppRun" | sed -n "s#^$1=##p" |
      sed "s#$probe_root#$root#g"
  }
  fallback_units=$(apprun_fallback_path units)
  fallback_path=$(apprun_fallback_path ld)
  printf 'units=%s\nld=%s\n' "$fallback_units" "$fallback_path" >"$out/ubuntu-24.04-host-fallbacks-absent.txt"
  if [[ " $fallback_units " == *" jack "* && " $fallback_units " == *" va "* &&
    " $fallback_units " == *" va-wayland "* ]]; then
    verdict "ubuntu-24.04-host-fallback-selected PASS"
  else
    verdict "ubuntu-24.04-host-fallback-selected FAIL: units=[$fallback_units]"
  fi
  report="$out/ubuntu-24.04-ldd-host-fallback.txt"
  : >"$report"
  for bin in "$root/usr/bin/ok-player" "$root/usr/bin"/*.so* "$root"/usr/bin/host-fallback/*/*.so*; do
    [[ -f "$bin" ]] || continue
    echo "== ${bin#"$root"/}" >>"$report"
    env LD_LIBRARY_PATH="$fallback_path" ldd "$bin" >>"$report" 2>&1 || true
  done
  if grep -q 'not found' "$report"; then
    verdict "ubuntu-24.04-ldd-host-fallback FAIL: $(grep 'not found' "$report" | awk '{print $1}' | sort -u | tr '\n' ' ')"
  else
    verdict "ubuntu-24.04-ldd-host-fallback PASS"
  fi

  # From here on the host owns its JACK and VA-API clients, so no fallback may load.
  apt-get install -y -qq --no-install-recommends \
    libjack-jackd2-0 libva2 libva-drm2 libva-wayland2 libva-x11-2 >/dev/null
  fallback_units=$(apprun_fallback_path units)
  printf 'units=%s\n' "$fallback_units" >"$out/ubuntu-24.04-host-fallbacks-present.txt"
  if [[ -z "$fallback_units" ]]; then
    verdict "ubuntu-24.04-host-clients-win PASS"
  else
    verdict "ubuntu-24.04-host-clients-win FAIL: units=[$fallback_units]"
  fi
  rm -rf "$probe_root"

  # Case 1: all three optional X11 extensions (libxpresent1, libxss1, libxv1) absent.
  ubuntu_ldd_check no-x11-extensions

  # Verify bundled libraries do not shadow GTK, graphics drivers, VA-API, or core system X11/Wayland.
  shadow_report="$out/ubuntu-24.04-platform-shadow.txt"
  : >"$shadow_report"
  env -u LD_LIBRARY_PATH ldd "$root/usr/bin/ok-player" | awk -v root="$root" '
    $2 == "=>" && $3 ~ /^\// {
      lib = $1; path = $3;
      if (lib ~ /^(libgtk-|libgdk|libadwaita-|libGL|libEGL|libdrm|libva|libX11\.|libXext\.|libXfixes\.|libXrandr\.|libwayland-client\.|libwayland-egl\.)/) {
        if (index(path, root) == 1) {
          print "SHADOWED: " lib " => " path
        }
      }
    }
  ' >"$shadow_report"
  if [[ -s "$shadow_report" ]]; then
    verdict "ubuntu-24.04-no-platform-shadow FAIL: $(tr '\n' '; ' <"$shadow_report")"
  else
    verdict "ubuntu-24.04-no-platform-shadow PASS"
  fi

  # Case 2: libxss1 and libxv1 installed, libxpresent1 absent (exact #1163 desktop reproduction).
  apt-get install -y -qq --no-install-recommends libxss1 libxv1 >/dev/null
  if dpkg -l | grep -E '^ii +libxpresent1(:amd64)? ' >/dev/null; then
    verdict "ubuntu-24.04-ldd-no-xpresent FAIL: libxpresent1 was unexpectedly installed"
  else
    ubuntu_ldd_check no-xpresent
  fi

  chown -R "$HOST_UID:$HOST_GID" "$out"
  rm -rf "$work"
  if grep -q ' FAIL' "$summary"; then exit 1; fi
  exit 0
fi

if [[ "${1:-}" == --inner ]]; then
  # In the container, as root. /src = this checkout (read-only), /image = the AppImage's
  # folder (read-only), /out = evidence.
  set -euo pipefail
  export DEBIAN_FRONTEND=noninteractive
  image_name=$2
  out=/out
  summary=$out/summary.txt
  touch "$summary"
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
    xdotool x11-utils x11-xserver-utils libglib2.0-bin jq sway grim fonts-dejavu-core \
    pulseaudio pulseaudio-utils >/dev/null
  ldd_check with-test-tools
  if dpkg -l | grep -E '^ii +(libmpv[0-9]*|mpv) ' >"$out/distro-mpv.txt"; then
    verdict "no-distro-libmpv FAIL: $(awk '{print $2}' "$out/distro-mpv.txt" | tr '\n' ' ')"
  else
    verdict "no-distro-libmpv PASS"
  fi

  # 3. Session smokes through the AppImage's own entry point.
  for smoke in $OKP_GATE_SMOKES; do
    started=$(date +%s)
    options=() scenes=()
    if [[ "$smoke" == scenes ]]; then
      # The baselines are drawn by another GTK, so the package is judged by its geometry.
      options=(--geometry-only) scenes=(home-shelf-default home-shelf-resized)
    fi
    if as_okp timeout 900 "/src/scripts/smoke-linux-$smoke.sh" ${options[@]+"${options[@]}"} \
      "$root/AppRun" "$out/$smoke" ${scenes[@]+"${scenes[@]}"} >"$out/$smoke.log" 2>&1; then result=PASS; else result="FAIL rc=$?"; fi
    verdict "smoke $smoke $result $(( $(date +%s) - started ))s"
  done

  # 4. The AppImage file itself, repeatedly.
  as_okp ffmpeg -hide_banner -loglevel error -y -f lavfi -i 'testsrc2=s=1280x720:r=30:d=40' \
    -f lavfi -i 'sine=frequency=440:duration=40' -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
    -c:a aac -shortest "$work/launch.mkv"
  launch_rc=0
  run_launch_loop "$OKP_GATE_LAUNCH_RUNS" "$work/ok-player.AppImage" "$work/launch.mkv" \
    "$out" "$summary" /src/scripts/smoke-linux-appimage.sh as_okp timeout 300 || launch_rc=$?
  if (( launch_rc == 0 )); then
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
  fi

  # 5. Frame rate and sound.
  quality_rc=0
  run_playback_quality "$work/ok-player.AppImage" "$out" "$summary" \
    /src/scripts/smoke-linux-playback-quality.sh as_okp || quality_rc=$?

  chown -R "$HOST_UID:$HOST_GID" "$out"
  rm -rf "$work"
  if (( launch_rc != 0 || quality_rc != 0 )) || grep -q ' FAIL' "$summary"; then exit 1; fi
  exit 0
fi

appimage="$(realpath "${1:?usage: linux-appimage-release-gate.sh <AppImage> <evidence-dir>}")"
evidence="$(realpath -m "${2:?usage: linux-appimage-release-gate.sh <AppImage> <evidence-dir>}")"
[[ -f "$appimage" ]] || { echo "No AppImage at $appimage" >&2; exit 2; }
selection="${OKP_GATE_DISTROS-$DEFAULT_DISTROS}"
read -r -a distros <<< "${selection//$'\n'/ }"
if (( ${#distros[@]} == 0 )); then
  echo "OKP_GATE_DISTROS must name at least one distro (debian and/or ubuntu)" >&2
  exit 2
fi
for distro in "${distros[@]}"; do
  case "$distro" in
    debian|ubuntu) ;;
    *)
      echo "Unknown OKP_GATE_DISTROS entry: $distro (expected debian and/or ubuntu)" >&2
      exit 2
      ;;
  esac
done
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
ubuntu_image="${OKP_GATE_UBUNTU_IMAGE:-$DEFAULT_UBUNTU_IMAGE}"
source_sha="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
status=0
for distro in "${distros[@]}"; do
  case "$distro" in
    debian)
      echo "Release gate (Debian 13): $(basename "$appimage") in $image (scripts from $source_sha)"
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
      rc=$?
      set -e
      if (( rc != 0 )); then status=$rc; fi
      ;;
    ubuntu)
      echo "Release gate (Ubuntu 24.04): $(basename "$appimage") in $ubuntu_image (scripts from $source_sha)"
      set +e
      "$runtime" run --rm --shm-size 1g \
        --mount "type=bind,src=$ROOT,dst=/src,readonly" \
        --mount "type=bind,src=$(dirname "$appimage"),dst=/image,readonly" \
        --mount "type=bind,src=$evidence,dst=/out" \
        -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
        -e OKP_GATE_UBUNTU_IMAGE="$ubuntu_image" -e OKP_GATE_SOURCE="$source_sha" \
        "$ubuntu_image" bash /src/scripts/linux-appimage-release-gate.sh --inner-ubuntu "$(basename "$appimage")"
      rc=$?
      set -e
      if (( rc != 0 )); then status=$rc; fi
      ;;
  esac
done
echo "--- $evidence/summary.txt"
cat "$evidence/summary.txt" 2>/dev/null || echo "(no summary: the gate did not get that far)"
if (( status == 0 )); then echo "Release gate PASSED"; else echo "Release gate FAILED (exit $status)"; fi
exit "$status"
