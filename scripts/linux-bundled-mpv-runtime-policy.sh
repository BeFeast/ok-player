#!/usr/bin/env bash
# Shared policy for libraries that must come from the target desktop stack.

okp_is_linux_glibc_runtime() {
  case "$1" in
    ld*.so.* | libc.so.* | libc_malloc_debug.so.* | libBrokenLocale.so.* | \
      libSegFault.so | libanl.so.* | libcidn.so.* | libdl.so.* | libm.so.* | \
      libmemusage.so | libmvec.so.* | \
      libnsl.so.* | libnss_*.so.* | libpcprofile.so | libpthread.so.* | \
      libresolv.so.* | librt.so.* | libthread_db.so.* | libutil.so.*)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

# JPEG has incompatible distro SONAMEs (Debian uses libjpeg.so.62 while Ubuntu
# uses libjpeg.so.8), but mpv links it directly for screenshot encoding. Keep
# the exact builder ABI in the private media closure under an OK Player SONAME
# so target TIFF/GDK modules cannot accidentally bind to the builder copy.
okp_is_linux_namespaced_media_source() {
  case "$1" in
    libjpeg.so.* | libturbojpeg.so.*)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

okp_linux_namespaced_media_soname() {
  local soname="${1:?okp_linux_namespaced_media_soname requires a SONAME}"
  okp_is_linux_namespaced_media_source "$soname" || return 1
  printf 'libokp-%s\n' "$soname"
}

# Audio client stacks and the VA-API client family are host integration, the
# same class as glibc and Mesa. libva loads the target's VA driver, whose entry
# point ABI and installation directory must match the target libva rather than
# the distribution that built the bundled media closure.
#
# For audio, libpipewire dlopens the host SPA plugin tree and speaks the host
# daemon protocol, while libpulse/libjack talk to host daemons. A bundled copy
# from a different distro era mixes client and plugin ABIs - the first
# container candidate shipped Debian libpipewire onto Ubuntu hosts and produced
# garbled audio plus an audio-clock-stalled video path (#670).
#
# The AppImage consequently assumes the host provides these client stacks -
# the same assumption this list has always made for libasound, mesa, and
# GTK. A desktop capable of running the GTK4 shell without any of
# pipewire/pulse/jack client libraries is not a supported target; the .deb
# declares them as Depends and the portability launch gate proves
# resolvability on both supported distro eras. The directly linked VA clients
# are required even when no usable VA device or driver is present; mpv can then
# take its existing software-decode fallback.
# Optional X11 extensions (libXpresent, libXss, libXv), libxcb-shape,
# libwebpmux, libwayland-cursor, and libdecor are not guaranteed on a stock
# Ubuntu 24.04 desktop with GTK4/libadwaita (#1163), so keep them out of the
# host platform list and bundle them alongside libmpv with $ORIGIN RUNPATH.
okp_is_linux_platform_runtime() {
  okp_is_linux_glibc_runtime "$1" && return 0
  case "$1" in
    libcrypt.so.* | libgcc_s.so.* | libGL.so.* | libEGL.so.* | libGLX.so.* | \
      libGLdispatch.so.* | libOpenGL.so.* | libdrm.so.* | libgbm.so.* | \
      libvulkan.so.* | libglib-2.0.so.* | libgobject-2.0.so.* | \
      libgio-2.0.so.* | libgmodule-2.0.so.* | libgthread-2.0.so.* | \
      libX11.so.* | libX11-xcb.so.* | libXau.so.* | libXcomposite.so.* | \
      libXcursor.so.* | libXdamage.so.* | libXdmcp.so.* | libXext.so.* | \
      libXfixes.so.* | libXi.so.* | libXinerama.so.* | libXrandr.so.* | \
      libXrender.so.* | libXtst.so.* | libXxf86vm.so.* | \
      libxcb.so.* | libxcb-dri2.so.* | libxcb-dri3.so.* | libxcb-glx.so.* | \
      libxcb-present.so.* | libxcb-randr.so.* | libxcb-render.so.* | \
      libxcb-shm.so.* | libxcb-sync.so.* | libxcb-xfixes.so.* | \
      libwayland-client.so.* | libwayland-egl.so.* | libwayland-server.so.* | \
      libcairo*.so.* | libpango*.so.* | libfontconfig.so.* | libfreetype.so.* | \
      libharfbuzz.so.* | libgraphite2.so.* | libfribidi.so.* | \
      libmount.so.* | libblkid.so.* | libselinux.so.* | libpcre2-*.so.* | \
      libffi.so.* | libdbus-1.so.* | libsystemd.so.* | libudev.so.* | \
      libva.so.* | libva-drm.so.* | libva-wayland.so.* | libva-x11.so.* | \
      libpipewire-*.so.* | libpulse.so.* | libpulsecommon-*.so | \
      libjack.so.* | \
      libasound*.so* | libjpeg*.so* | libturbojpeg*.so* | libtiff*.so* | \
      libwebp.so.* | libpng*.so* | libxkbcommon*.so.* | \
      libepoxy.so.* | \
      libgtk-*.so.* | libgdk*.so.* | libadwaita-*.so.*)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

okp_verify_linux_bundled_runtime_manifest() {
  local manifest="$1" checksum file_name extra soname
  [[ -f "$manifest" ]] || {
    echo "Bundled runtime manifest is missing: $manifest" >&2
    return 1
  }

  while read -r checksum file_name extra; do
    [[ "$checksum" =~ ^[0-9a-f]{64}$ && -n "$file_name" && -z "${extra:-}" ]] || {
      echo "Bundled runtime manifest contains a malformed entry" >&2
      return 1
    }
    file_name="${file_name#\*}"
    soname="${file_name##*/}"
    if okp_is_linux_platform_runtime "$soname"; then
      echo "Bundled runtime manifest shadows target platform library: $soname" >&2
      return 1
    fi
  done <"$manifest"
}

okp_verify_no_linux_glibc_runtime_files() {
  local root="$1" object soname failures=0
  [[ -d "$root" ]] || {
    echo "Bundled runtime directory is missing: $root" >&2
    return 1
  }

  shopt -s nullglob globstar
  for object in "$root"/**; do
    [[ -f "$object" || -L "$object" ]] || continue
    soname="${object##*/}"
    if okp_is_linux_glibc_runtime "$soname"; then
      echo "Bundled runtime contains target glibc component: $soname" >&2
      failures=1
    fi
  done
  (( failures == 0 ))
}

# Run one UI smoke in a disposable output directory and a fresh XDG persistence
# namespace. Back-to-back package checks must not inherit settings, history, or
# cached state from an earlier lane. Exit 75 is reserved for D-Bus/X/Xfwm
# session infrastructure, so only that status receives one retry; product
# assertions and every other command failure return immediately.
okp_run_linux_smoke_with_infra_retry() {
  local label="${1:?okp_run_linux_smoke_with_infra_retry requires a label}"
  local output_dir="${2:?okp_run_linux_smoke_with_infra_retry requires an output directory}"
  local evidence_root="${3:?okp_run_linux_smoke_with_infra_retry requires an evidence root}"
  shift 3
  (( $# > 0 )) || {
    echo "okp_run_linux_smoke_with_infra_retry requires a command" >&2
    return 2
  }

  local infra_exit_code="${OKP_SESSION_INFRA_EXIT_CODE:-75}"
  local attempt attempt_dir evidence_dir status xdg_dir
  if [[ ! "$infra_exit_code" =~ ^[1-9][0-9]{0,2}$ ]] || (( infra_exit_code > 255 )); then
    echo "OKP_SESSION_INFRA_EXIT_CODE must be an integer from 1 through 255" >&2
    return 2
  fi

  for attempt in 1 2; do
    attempt_dir="${output_dir}-attempt-${attempt}"
    rm -rf -- "$attempt_dir"
    mkdir -p -- "$attempt_dir"
    # Keep the directory visible so the workflow artifact glob retains it when
    # a failed attempt is copied into the evidence tree.
    xdg_dir="$attempt_dir/xdg"
    mkdir -p -- \
      "$xdg_dir/config" "$xdg_dir/state" "$xdg_dir/cache" "$xdg_dir/data"

    set +e
    XDG_CONFIG_HOME="$xdg_dir/config" \
      XDG_STATE_HOME="$xdg_dir/state" \
      XDG_CACHE_HOME="$xdg_dir/cache" \
      XDG_DATA_HOME="$xdg_dir/data" \
      OKP_SMOKE_OUTPUT_DIR="$attempt_dir" \
      OKP_SMOKE_ATTEMPT="$attempt" \
      "$@"
    status=$?
    set -e

    if (( status == 0 )); then
      rm -rf -- "$xdg_dir"
      rm -rf -- "$output_dir"
      mv -- "$attempt_dir" "$output_dir"
      return 0
    fi

    evidence_dir="$evidence_root/$label/attempt-$attempt"
    rm -rf -- "$evidence_dir"
    mkdir -p -- "$evidence_dir"
    cp -a -- "$attempt_dir"/. "$evidence_dir"/
    rm -rf -- "$xdg_dir"
    printf 'label=%s\nattempt=%s\nexit_status=%s\n' "$label" "$attempt" "$status" \
      >"$evidence_dir/retry-evidence.txt"

    if (( status != infra_exit_code )); then
      printf 'failure_kind=command\nretried=false\n' >>"$evidence_dir/retry-evidence.txt"
      return "$status"
    fi

    printf 'failure_kind=session-infra\n' >>"$evidence_dir/retry-evidence.txt"
    if (( attempt == 1 )); then
      printf 'retried=true\n' >>"$evidence_dir/retry-evidence.txt"
      echo "Retrying $label once after isolated session infrastructure failed" >&2
      continue
    fi
    printf 'retried=false\n' >>"$evidence_dir/retry-evidence.txt"
    return "$status"
  done
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  set -euo pipefail
  okp_verify_linux_bundled_runtime_manifest \
    "${1:?usage: linux-bundled-mpv-runtime-policy.sh <bundled-runtime.sha256>}"
  echo "Bundled runtime manifest contains media-only dependencies."
fi
