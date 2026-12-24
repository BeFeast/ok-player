#!/usr/bin/env bash
# The pinned inputs of the hosted macOS jobs (.github/workflows/macos-player-preview.yml), the
# same on the Mac that builds the app and on every Mac that helps:
#
#   macos-ci-inputs.sh runtime    assemble the libmpv runtime from upstream; OKP_MPV_PREFIX
#   macos-ci-inputs.sh ffmpeg     fetch the static ffmpeg; OKP_VERIFY_FFMPEG
#   macos-ci-inputs.sh fixtures   the films of the smoke and of the subtitle tests, made with
#                                 that ffmpeg; OKP_MACOS_SUBTITLE_FIXTURES
#
# The addresses and SHA-256 sums come from the workflow's environment. Everything goes below
# RUNNER_TEMP, and the variables named above go to GITHUB_ENV.
set -Eeuo pipefail

inputs="${RUNNER_TEMP:?}/inputs"
mkdir -p "$inputs"

runtime() {
  prefix="$RUNNER_TEMP/ok-player-macos-runtime"
  curl --fail --silent --show-error --location --retry 3 "$RUNTIME_URL" -o "$inputs/libs.tar.gz"
  printf '%s  %s\n' "$RUNTIME_SHA256" "$inputs/libs.tar.gz" | shasum -a 256 -c -
  curl --fail --silent --show-error --location --retry 3 "$HEADERS_URL" -o "$inputs/mpv.tar.gz"
  printf '%s  %s\n' "$HEADERS_SHA256" "$inputs/mpv.tar.gz" | shasum -a 256 -c -
  mkdir -p "$inputs/libs" "$inputs/mpv" "$prefix/lib" "$prefix/include/mpv"
  tar -xzf "$inputs/libs.tar.gz" -C "$inputs/libs"
  cp "$inputs/libs/libmpv-libs_v0.7.2_macos-arm64-video-full/"*.dylib "$prefix/lib/"
  tar -xzf "$inputs/mpv.tar.gz" -C "$inputs/mpv" mpv-0.36.0/libmpv
  for header in client render render_gl stream_cb; do
    cp "$inputs/mpv/mpv-0.36.0/libmpv/$header.h" "$prefix/include/mpv/"
  done
  python3 -I - "$prefix" "$RUNTIME_URL" "$RUNTIME_SHA256" "$HEADERS_URL" "$HEADERS_SHA256" <<'PYTHON'
import hashlib, json, pathlib, struct, sys

prefix = pathlib.Path(sys.argv[1])

def load_commands(path):
    # LC_ID_DYLIB, LC_LOAD_DYLIB and LC_RPATH, in load-command order.
    data = path.read_bytes()
    magic, _, _, _, ncmds, _, _, _ = struct.unpack_from("<8I", data, 0)
    if magic != 0xFEEDFACF:
        raise SystemExit(f"{path.name} is not a 64-bit Mach-O file")
    offset, result = 32, []
    for _ in range(ncmds):
        cmd, size = struct.unpack_from("<2I", data, offset)
        if cmd in (0xC, 0xD, 0x8000001C):
            start = offset + struct.unpack_from("<I", data, offset + 8)[0]
            value = data[start:data.index(b"\0", start)].decode()
            result.append({"command": hex(cmd), "value": value})
        offset += size
    return result

libraries = [
    {
        "name": lib.name,
        "sha256": hashlib.sha256(lib.read_bytes()).hexdigest(),
        "load_commands": load_commands(lib),
    }
    for lib in sorted((prefix / "lib").glob("*.dylib"))
]
provenance = {
    "runtime": "media-kit/libmpv-darwin-build v0.7.2 macos-arm64-video-full",
    "mpv_version": "0.36.0",
    "upstream_url": sys.argv[2],
    "upstream_sha256": sys.argv[3],
    "matching_header_source": sys.argv[4],
    "matching_header_archive_sha256": sys.argv[5],
    "header_version_provenance": "https://github.com/media-kit/libmpv-darwin-build/blob/v0.7.2/packages.lock.nix",
    "architecture": "arm64",
    "libraries": libraries,
    "native_execution": "pending",
}
(prefix / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n")
PYTHON
  # Same provenance bytes as the Forgejo runtime package: same dylib set and contents.
  printf '%s  %s\n' "$PROVENANCE_SHA256" "$prefix/provenance.json" | shasum -a 256 -c -
  echo "OKP_MPV_PREFIX=$prefix" >> "$GITHUB_ENV"
}

ffmpeg() {
  curl --fail --silent --show-error --location --retry 3 "$FFMPEG_WHEEL_URL" -o "$inputs/ffmpeg.whl"
  printf '%s  %s\n' "$FFMPEG_WHEEL_SHA256" "$inputs/ffmpeg.whl" | shasum -a 256 -c -
  mkdir -p "$inputs/ffmpeg"
  unzip -q -j "$inputs/ffmpeg.whl" "$FFMPEG_WHEEL_MEMBER" -d "$inputs/ffmpeg"
  ffmpeg="$inputs/ffmpeg/${FFMPEG_WHEEL_MEMBER##*/}"
  chmod +x "$ffmpeg"
  echo "OKP_VERIFY_FFMPEG=$ffmpeg" >> "$GITHUB_ENV"
}

fixtures() {
  ffmpeg="${OKP_VERIFY_FFMPEG:?Run macos-ci-inputs.sh ffmpeg first}"
  "$ffmpeg" -hide_banner -version > "$inputs/ffmpeg-version.txt"
  head -n 1 "$inputs/ffmpeg-version.txt" | tee -a "$OKP_MACOS_OUTPUT/toolchain.txt"
  "$ffmpeg" -nostdin -hide_banner -loglevel error \
    -f lavfi -i testsrc2=size=640x360:rate=30:duration=12 \
    -f lavfi -i sine=frequency=440:sample_rate=48000:duration=12 \
    -map 0:v -map 1:a -c:v libx264 -profile:v high -pix_fmt yuv420p -threads 1 \
    -c:a aac -b:a 96k -ac 1 -map_metadata -1 -fflags +bitexact -flags +bitexact \
    -movflags +faststart "$inputs/smoke.mp4"
  # A flat gray frame lets the OpenGL test distinguish white glyphs from video.
  # Both cues leave a blank lead-in, then stay visible long enough for CI.
  cat > "$inputs/subtitle-sidecar.srt" <<'SRT'
1
00:00:02,000 --> 00:00:09,000
EXTERNAL SRT
SRT
  cat > "$inputs/embedded-rus.srt" <<'SRT'
1
00:00:02,000 --> 00:00:09,000
ВСТРОЕННЫЕ СУБТИТРЫ
SRT
  "$ffmpeg" -nostdin -hide_banner -loglevel error \
    -f lavfi -i color=c=0x303030:s=640x360:r=24:d=10 \
    -c:v libx264 -pix_fmt yuv420p -threads 1 -movflags +faststart "$inputs/subtitle-sidecar.mp4"
  "$ffmpeg" -nostdin -hide_banner -loglevel error \
    -i "$inputs/subtitle-sidecar.mp4" -i "$inputs/subtitle-sidecar.srt" -i "$inputs/embedded-rus.srt" \
    -map 0:v -map 1:s -map 2:s -c:v copy -c:s srt \
    -metadata:s:s:0 language=eng -disposition:s:0 default \
    -metadata:s:s:1 language=rus -disposition:s:1 0 "$inputs/subtitle-embedded.mkv"
  echo "OKP_MACOS_SUBTITLE_FIXTURES=$inputs" >> "$GITHUB_ENV"
  (cd "$inputs" && shasum -a 256 smoke.mp4 subtitle-sidecar.{mp4,srt} subtitle-embedded.mkv) \
    | tee "$OKP_MACOS_OUTPUT/fixture-sha256.txt"
}

case "${1:-}" in
  runtime | ffmpeg | fixtures) "$1" ;;
  *) echo "usage: macos-ci-inputs.sh runtime|ffmpeg|fixtures" >&2; exit 64 ;;
esac
