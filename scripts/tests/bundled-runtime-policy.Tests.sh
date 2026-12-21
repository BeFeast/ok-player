#!/usr/bin/env bash
# Behavioural coverage for the bundled-runtime platform policy (#670, #809).
# The policy is the single decision point that keeps host-integration
# libraries out of the bundled closure; these checks execute the actual
# predicate the collector and the portability verifier call.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/scripts/linux-bundled-mpv-runtime-policy.sh"

fail() { echo "FAIL: $1" >&2; exit 1; }

WORK="$(mktemp -d -t okp-bundled-runtime-policy.XXXXXX)"
trap 'rm -rf -- "$WORK"' EXIT

# Host-integration libraries must be excluded from the bundle. The audio
# client stack entries are the #670 regression. The VA-API entries are the #809
# regression: a builder libva cannot load a target driver that uses a newer
# __vaDriverInit ABI, even though both expose the same public SONAME.
for lib in \
  libva.so.2 libva-drm.so.2 libva-wayland.so.2 libva-x11.so.2 \
  libpipewire-0.3.so.0 libpulse.so.0 libpulsecommon-17.0.so libjack.so.0 \
  libasound.so.2 libc.so.6 libGL.so.1 libX11.so.6 libXext.so.6 libXrandr.so.2 \
  libxcb.so.1 libwayland-client.so.0 libwayland-egl.so.1 \
  libwebp.so.7 libwebpdemux.so.2 libgtk-4.so.1; do
  okp_is_linux_platform_runtime "$lib" \
    || fail "$lib must be treated as host platform runtime (excluded from the bundle)"
done

# Media libraries and optional X11/Wayland/WebP extensions not guaranteed on a
# stock Ubuntu 24.04 desktop (#1163) must stay bundled - an over-broad pattern
# here would hollow out the closure and break standalone AppImage launch.
for lib in \
  libmpv.so.2 libavcodec.so.61 libplacebo.so.349 libx264.so.164 libass.so.9 \
  libXpresent.so.1 libXss.so.1 libXv.so.1 libxcb-shape.so.0 \
  libwebpmux.so.3 libwayland-cursor.so.0 libdecor-0.so.0; do
  okp_is_linux_platform_runtime "$lib" \
    && fail "$lib must stay in the bundled closure, not be delegated to the host"
done

# A manifest is the package boundary, so exercise its verifier rather than
# merely asking the predicate. Every builder VA client must make an otherwise
# valid runtime manifest fail.
REJECTED="$WORK/rejected"
mkdir -p "$REJECTED"
for lib in libva.so.2 libva-drm.so.2 libva-wayland.so.2 libva-x11.so.2; do
  printf 'builder copy of %s\n' "$lib" >"$REJECTED/$lib"
  (
    cd "$REJECTED"
    sha256sum -- "$lib" >bundled-runtime.sha256
  )
  if "$ROOT/scripts/linux-bundled-mpv-runtime-policy.sh" \
      "$REJECTED/bundled-runtime.sha256" >"$WORK/manifest.out" 2>&1; then
    fail "a bundled runtime manifest carrying $lib must be rejected"
  fi
  rm -f -- "$REJECTED/$lib"
done

# Drive the actual collector with deterministic ldd output. The fake tool only
# supplies the builder resolution graph; enqueueing, platform filtering,
# copying, manifest generation, and final policy verification are all the
# production path. libavcodec models the media closure that must remain
# bundled, while all four VA clients model the closure that must stay on the
# target.
BUILDER="$WORK/builder"
STUB_BIN="$WORK/bin"
COLLECTED="$WORK/collected"
mkdir -p "$BUILDER" "$STUB_BIN"
for lib in \
  libmpv.so.2 libavcodec.so.61 \
  libXpresent.so.1 libXss.so.1 libXv.so.1 libX11.so.6 \
  libva.so.2 libva-drm.so.2 libva-wayland.so.2 libva-x11.so.2; do
  printf 'fixture object %s\n' "$lib" >"$BUILDER/$lib"
done

cat >"$STUB_BIN/ldd" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
object="${1##*/}"
case "$object" in
  libmpv.so.2)
    printf '\tlibavcodec.so.61 => %s/libavcodec.so.61 (0x1)\n' "$OKP_TEST_BUILDER"
    for lib in libXpresent.so.1 libXss.so.1 libXv.so.1 libX11.so.6 \
      libva.so.2 libva-drm.so.2 libva-wayland.so.2 libva-x11.so.2; do
      printf '\t%s => %s/%s (0x1)\n' "$lib" "$OKP_TEST_BUILDER" "$lib"
    done
    ;;
  libavcodec.so.61)
    printf '\tlibva.so.2 => %s/libva.so.2 (0x1)\n' "$OKP_TEST_BUILDER"
    ;;
esac
STUB
cat >"$STUB_BIN/patchelf" <<'STUB'
#!/usr/bin/env bash
exit 0
STUB
cat >"$STUB_BIN/readelf" <<'STUB'
#!/usr/bin/env bash
exit 0
STUB
chmod 755 "$STUB_BIN/ldd" "$STUB_BIN/patchelf" "$STUB_BIN/readelf"

PATH="$STUB_BIN:$PATH" OKP_TEST_BUILDER="$BUILDER" \
  "$ROOT/scripts/collect-linux-bundled-mpv-runtime.sh" \
  "$BUILDER/libmpv.so.2" "$COLLECTED" >"$WORK/collector.out"

[[ -f "$COLLECTED/libmpv.so.2" ]] \
  || fail "the collector must retain libmpv"
[[ -f "$COLLECTED/libavcodec.so.61" ]] \
  || fail "the collector must retain the bundled media closure"
for lib in libXpresent.so.1 libXss.so.1 libXv.so.1; do
  [[ -f "$COLLECTED/$lib" ]] \
    || fail "the collector must retain optional X11 extension $lib (#1163)"
done
if [[ -e "$COLLECTED/libX11.so.6" ]]; then
  fail "the collector must not copy core host X11 library libX11.so.6"
fi
if compgen -G "$COLLECTED/libva*.so*" >/dev/null; then
  fail "the collector must not copy builder VA-API clients"
fi
(
  cd "$COLLECTED"
  sha256sum --check bundled-runtime.sha256 >/dev/null
)
"$ROOT/scripts/linux-bundled-mpv-runtime-policy.sh" \
  "$COLLECTED/bundled-runtime.sha256" >/dev/null

echo "ok: collector and manifest keep VA-API/audio host integration out and the media closure bundled"

# AppImage host fallbacks (#1227): the clients the bundle links but the host
# owns get builder copies outside the closure, one unit per coherent group.
for pair in libjack.so.0:jack libva.so.2:va libva-drm.so.2:va libva-x11.so.2:va \
  libva-wayland.so.2:va-wayland; do
  [[ "$(okp_linux_appimage_host_fallback_unit "${pair%%:*}")" == "${pair#*:}" ]] \
    || fail "${pair%%:*} must be host fallback unit ${pair#*:}"
done
for lib in libpipewire-0.3.so.0 libpulse.so.0 libasound.so.2 libGL.so.1 libgtk-4.so.1 \
  libmpv.so.2 libavcodec.so.61; do
  okp_linux_appimage_host_fallback_unit "$lib" >/dev/null \
    && fail "$lib must not become an AppImage host fallback"
done

PACK="$WORK/pack"
FALLBACK="$WORK/pack/host-fallback"
mkdir -p "$PACK"
for lib in libmpv.so.2 libavutil.so.59 libavdevice.so.61 libdb-5.3.so libstdc++.so.6; do
  printf 'pack object %s\n' "$lib" >"$PACK/$lib"
done
for lib in libjack.so.0 libva.so.2 libva-drm.so.2 libva-x11.so.2 libva-wayland.so.2; do
  printf 'builder object %s\n' "$lib" >"$BUILDER/$lib"
done
cat >"$STUB_BIN/readelf" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == -h ]] && exit 0
object="${2##*/}"
needed() { for lib in "$@"; do printf ' 0x1 (NEEDED) Shared library: [%s]\n' "$lib"; done; }
case "$object" in
  libmpv.so.2) needed libavutil.so.59 libjack.so.0 libva.so.2 libva-wayland.so.2 libX11.so.6 ;;
  libavutil.so.59) needed libva.so.2 libva-drm.so.2 libva-x11.so.2 ;;
  libavdevice.so.61) needed libjack.so.0 ;;
  libjack.so.0) needed libdb-5.3.so libstdc++.so.6 libgcc_s.so.1 libc.so.6 ;;
  libva-drm.so.2) needed libva.so.2 libdrm.so.2 ;;
  libva-wayland.so.2) needed libva.so.2 libwayland-client.so.0 ;;
  libva-x11.so.2) needed libva.so.2 libX11.so.6 ;;
  libva.so.2) needed libc.so.6 ;;
esac
STUB
cat >"$STUB_BIN/ldd" <<'STUB'
#!/usr/bin/env bash
for lib in libjack.so.0 libva.so.2 libva-drm.so.2 libva-x11.so.2 libva-wayland.so.2; do
  printf '\t%s => %s/%s (0x1)\n' "$lib" "$OKP_TEST_BUILDER" "$lib"
done
STUB
chmod 755 "$STUB_BIN/readelf" "$STUB_BIN/ldd"
PATH="$STUB_BIN:$PATH" OKP_TEST_BUILDER="$BUILDER" \
  "$ROOT/scripts/collect-linux-appimage-host-fallbacks.sh" "$PACK" "$FALLBACK" >"$WORK/fallback.out" 2>&1 \
  || { cat "$WORK/fallback.out" >&2; fail "the host fallback collector must accept the modelled pack"; }
for file in jack/libjack.so.0 va/libva.so.2 va/libva-drm.so.2 va/libva-x11.so.2 \
  va-wayland/libva-wayland.so.2; do
  [[ -f "$FALLBACK/$file" ]] || fail "the host fallback collector must place $file"
done
for lib in libjack.so.0 libva.so.2 libva-wayland.so.2; do
  [[ ! -e "$PACK/$lib" ]] || fail "$lib must stay out of the bundled closure"
done
okp_verify_linux_appimage_host_fallbacks "$FALLBACK" \
  || fail "the collected host fallbacks must verify"

# The verifier rejects a library outside the policy, a misplaced unit member,
# and a va unit missing one of its three clients.
cp -a "$FALLBACK" "$WORK/stray"
printf 'stray\n' >"$WORK/stray/jack/libpulse.so.0"
(cd "$WORK/stray" && sha256sum -- */*.so* | sort -k2 >host-fallback.sha256)
okp_verify_linux_appimage_host_fallbacks "$WORK/stray" 2>/dev/null \
  && fail "a host fallback outside the policy must be rejected"
cp -a "$FALLBACK" "$WORK/misplaced"
mv "$WORK/misplaced/va-wayland/libva-wayland.so.2" "$WORK/misplaced/va/libva-wayland.so.2"
(cd "$WORK/misplaced" && sha256sum -- */*.so* | sort -k2 >host-fallback.sha256)
okp_verify_linux_appimage_host_fallbacks "$WORK/misplaced" 2>/dev/null \
  && fail "libva-wayland outside its own unit must be rejected"
cp -a "$FALLBACK" "$WORK/partial"
rm "$WORK/partial/va/libva-x11.so.2"
(cd "$WORK/partial" && sha256sum -- */*.so* | sort -k2 >host-fallback.sha256)
okp_verify_linux_appimage_host_fallbacks "$WORK/partial" 2>/dev/null \
  && fail "an incomplete va unit must be rejected"

# A fallback that needs something neither the host platform nor the pack
# provides would fail at launch on exactly the hosts it exists for.
rm "$PACK/libdb-5.3.so"
if PATH="$STUB_BIN:$PATH" OKP_TEST_BUILDER="$BUILDER" \
  "$ROOT/scripts/collect-linux-appimage-host-fallbacks.sh" "$PACK" "$WORK/unresolved" >/dev/null 2>&1; then
  fail "a host fallback with an unbundled private dependency must be rejected"
fi

echo "ok: AppImage host fallbacks carry only whole policy units and resolve against the pack"
