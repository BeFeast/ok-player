#!/usr/bin/env bash
# Copy the AppImage-only host fallback libraries (#1227) next to a pack directory.
#
#   collect-linux-appimage-host-fallbacks.sh <pack-dir> <output-dir>
#
# <pack-dir> holds the player and the bundled libmpv closure (usr/bin of the
# AppDir). Every SONAME those objects request that the policy names as a host
# fallback (libjack, the VA-API clients) is copied from the builder into
# <output-dir>/<unit>/, with a RUNPATH that reaches the bundled closure two
# levels up. AppRun decides at launch whether a unit is used; see
# okp_linux_appimage_host_fallback_unit in linux-bundled-mpv-runtime-policy.sh.
set -euo pipefail

# candidate-required-tools: awk cmp cp ldd mkdir patchelf readelf rm sha256sum sort

PACK_DIR="${1:?usage: collect-linux-appimage-host-fallbacks.sh <pack-dir> <output-dir>}"
OUTPUT="${2:?usage: collect-linux-appimage-host-fallbacks.sh <pack-dir> <output-dir>}"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

source "$SCRIPT_DIR/linux-bundled-mpv-runtime-policy.sh"

for tool in awk cmp cp ldd mkdir patchelf readelf rm sha256sum sort; do
  command -v "$tool" >/dev/null 2>&1 || { echo "Missing required tool: $tool" >&2; exit 127; }
done
[[ -d "$PACK_DIR" ]] || { echo "Pack directory is missing: $PACK_DIR" >&2; exit 1; }

needed_sonames() {
  readelf -d "$1" 2>/dev/null | awk '/\(NEEDED\)/ { gsub(/^.*\[/, ""); gsub(/\].*$/, ""); print }'
}

resolved_path() {
  local object="$1" soname="$2" listing
  # Read the whole listing first: an awk that exits on the first match would
  # close the pipe under ldd, and pipefail would turn that into a silent exit.
  listing="$(LD_LIBRARY_PATH="$PACK_DIR" ldd "$object")"
  awk -v soname="$soname" '
    !found && $1 == soname && $2 == "=>" && $3 ~ /^\// { print $3; found = 1 }
  ' <<<"$listing"
}

rm -rf -- "$OUTPUT"
mkdir -p -- "$OUTPUT"

declare -A copied=()
for object in "$PACK_DIR"/*; do
  [[ -f "$object" ]] || continue
  readelf -h "$object" >/dev/null 2>&1 || continue
  while IFS= read -r soname; do
    [[ -n "$soname" ]] || continue
    unit="$(okp_linux_appimage_host_fallback_unit "$soname")" || continue
    [[ -z "${copied[$soname]+present}" ]] || continue
    source_path="$(resolved_path "$object" "$soname")"
    [[ -n "$source_path" && -f "$source_path" ]] || {
      echo "Builder cannot resolve host fallback $soname requested by ${object##*/}" >&2
      exit 1
    }
    mkdir -p -- "$OUTPUT/$unit"
    cp -L --preserve=mode,timestamps -- "$source_path" "$OUTPUT/$unit/$soname"
    copied[$soname]="$OUTPUT/$unit/$soname"
    printf 'Host fallback %s/%s from %s\n' "$unit" "$soname" "$source_path" >&2
  done < <(needed_sonames "$object")
done

# A unit must be complete even when the bundle only requests part of it: a host
# that lacks libva gets libva-drm and libva-x11 from the same release.
for soname in "${!copied[@]}"; do
  unit="$(okp_linux_appimage_host_fallback_unit "$soname")"
  [[ "$unit" == va ]] || continue
  for member in libva.so.2 libva-drm.so.2 libva-x11.so.2; do
    [[ -n "${copied[$member]+present}" ]] && continue
    source_path="$(resolved_path "${copied[$soname]}" "$member")"
    if [[ -z "$source_path" ]]; then
      for candidate in /usr/lib/x86_64-linux-gnu/"$member" /usr/lib64/"$member" /usr/lib/"$member"; do
        [[ -f "$candidate" ]] && { source_path="$candidate"; break; }
      done
    fi
    [[ -n "$source_path" && -f "$source_path" ]] || {
      echo "Builder has no $member to complete the va host fallback unit" >&2
      exit 1
    }
    cp -L --preserve=mode,timestamps -- "$source_path" "$OUTPUT/va/$member"
    copied[$member]="$OUTPUT/va/$member"
  done
done

(( ${#copied[@]} > 0 )) || {
  echo "The pack requests no host fallback library; nothing to collect" >&2
}

for soname in "${!copied[@]}"; do
  object="${copied[$soname]}"
  patchelf --set-rpath '$ORIGIN:$ORIGIN/../..' "$object"
  # A fallback may lean on the host platform, on another fallback unit, or on
  # the bundled closure in the pack directory - never on anything else.
  while IFS= read -r needed; do
    [[ -n "$needed" ]] || continue
    okp_linux_appimage_host_fallback_unit "$needed" >/dev/null && continue
    okp_is_linux_platform_runtime "$needed" && continue
    [[ -f "$PACK_DIR/$needed" ]] && continue
    echo "Host fallback $soname needs $needed, which is neither platform nor bundled" >&2
    exit 1
  done < <(needed_sonames "$object")
done

(
  cd "$OUTPUT"
  shopt -s nullglob
  files=(*/*.so*)
  if (( ${#files[@]} > 0 )); then
    sha256sum -- "${files[@]}" | sort -k2
  fi
) >"$OUTPUT/host-fallback.sha256"

okp_verify_linux_appimage_host_fallbacks "$OUTPUT"
printf '%s\n' "$OUTPUT"
