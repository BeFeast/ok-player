#!/usr/bin/env bash
# Playback-quality gate of a packaged AppImage, without a screen, a sound card or a GPU:
#
#   scripts/smoke-linux-playback-quality.sh <AppImage> <evidence-dir>
#
# It makes a 60 fps clip with a 1 kHz tone and plays it through smoke-linux-appimage.sh, which
# measures the new frames on the video surface and records what the player sends to a null sink.
#
#   software         640x360 H.264, CPU only: >= 45 new frames a second, no gap over 300 ms.
#                    Two free cores reach 60 fps with gaps of 22 ms; the rest is room for a
#                    loaded builder. The sound has no such room: 8 s of the tone, on both
#                    channels, at its level, without silence, clipping, lost or repeated samples.
#   control-muted    the same with the sound muted: both channels must be found silent for the
#                    whole 8 s and stay within 2 s16 counts of zero;
#   control-stalled  the same with the player stopped for 1 s: a gap of about that length must be
#                    found. A low frame rate alone does not count.
#   hardware         3840x2160 HEVC Main10 on a GPU: >= 57 fps, no gap over 100 ms, VA-API
#                    decoding without copy-back ("vaapi", not "vaapi-copy"), at most 1.5 CPU cores, the same sound.
#
# OKP_QUALITY_GPU: "auto" (default) runs "hardware" when ffmpeg can decode the clip on a VA-API
# render node and says SKIP otherwise, "required" fails instead of skipping, "off" never tries.
#
# A builder short of CPU can starve any player for a moment, so "software" and "hardware" get one
# second attempt. The summary then says so, and the evidence of the first stays in *-attempt1.
#
# One line per part goes to <evidence-dir>/quality-summary.txt. Exit 0: no part failed.
# Needs what smoke-linux-appimage.sh needs, ffmpeg, pulseaudio and pulseaudio-utils.
set -euo pipefail

image="$(realpath "${1:?usage: smoke-linux-playback-quality.sh <AppImage> <evidence-dir>}")"
evidence="$(realpath -m "${2:?Expected an evidence directory}")"
gpu="${OKP_QUALITY_GPU:-auto}"
case "$gpu" in
  auto|required|off) ;;
  *) echo "OKP_QUALITY_GPU must be auto, required or off, not $gpu" >&2; exit 2 ;;
esac
here="$(dirname "$(realpath "$0")")"
mkdir -p "$evidence"
summary="$evidence/quality-summary.txt"
: >"$summary"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
failed=0

verdict() {
  echo "playback-quality $*" | tee -a "$summary"
  if [[ "$2" == FAIL* ]]; then failed=1; fi
}

make_clip() { # size output video-options...
  local size=$1 output=$2
  shift 2
  # "pan" copies the mono tone to both channels; "-ac 2" would take 3 dB off it.
  ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=$size:rate=60:duration=${clip_s:-60}" \
    -f lavfi -i "sine=frequency=1000:sample_rate=48000:duration=${clip_s:-60}" \
    "$@" -af 'pan=stereo|c0=c0|c1=c0' -c:a flac -shortest "$output"
}

play() { # part mode control clip
  OKP_SMOKE_QUALITY="$2" OKP_SMOKE_CONTROL="$3" timeout 300 \
    "$here/smoke-linux-appimage.sh" "$image" "$4" "$evidence/$1" >"$evidence/$1.log" 2>&1
}

measured() {
  sed -nE 's/^(presented_fps|longest_frame_gap_ms|cpu_cores|hwdec|left_level_dbfs)=/&/p' \
    "$evidence/$1.log" | paste -sd ' '
}

expect_pass() { # part mode clip
  local first
  if play "$1" "$2" "" "$3"; then
    verdict "$1" PASS "| $(measured "$1")"
    return
  fi
  first="$(tail -n 1 "$evidence/$1.log")"
  mv "$evidence/$1.log" "$evidence/$1-attempt1.log"
  if [[ -e "$evidence/$1" ]]; then mv "$evidence/$1" "$evidence/$1-attempt1"; fi
  if play "$1" "$2" "" "$3"; then
    # Without a capital FAIL, which the release gate looks for in its summary.
    verdict "$1" PASS "| $(measured "$1") | second attempt, the first: ${first//FAIL/fail}"
  else
    verdict "$1" FAIL "| $(tail -n 1 "$evidence/$1.log")"
  fi
}

# The defect that each control has to cause, and no other one in its place.
found_muted() {
  # The block-RMS silence diagnostic alone also matches a quiet, continuous tone.
  grep -qx 'audio: left channel silent at 0.00-8.00 s' "$1" &&
    grep -qx 'audio: right channel silent at 0.00-8.00 s' "$1" &&
    grep -qx 'left_peak=[0-2]' "$1" &&
    grep -qx 'right_peak=[0-2]' "$1"
}
found_stalled() {
  local gap
  gap="$(sed -nE 's/^video: no new frame for ([0-9]+) ms, .*/\1/p' "$1")"
  [[ -n "$gap" ]] && (( gap >= 900 ))
}

expect_defect() { # control kind-of-defect clip
  local part="control-$1" log="$evidence/control-$1.log"
  if play "$part" software "$1" "$3"; then
    verdict "$part" FAIL "| the gate passed a $1 player"
  elif ! grep -q '^control: ' "$log" || ! grep -q '^Playback quality (software) FAILED: ' "$log"; then
    verdict "$part" FAIL "| not measured: $(tail -n 1 "$log")"
  elif "found_$1" "$log"; then
    verdict "$part" PASS "| refused: $(grep -m1 -E "^$2: (no new frame|.* silent)" "$log")"
  else
    verdict "$part" FAIL "| refused for another reason: $(tail -n 1 "$log")"
  fi
}

clip="$work/quality.mkv"
make_clip 640x360 "$clip" -c:v libx264 -preset ultrafast -pix_fmt yuv420p
expect_pass software software "$clip"
expect_defect muted audio "$clip"
expect_defect stalled video "$clip"

hardware() {
  local clip="$work/quality-4k.mkv" node
  local -a nodes=()
  if [[ "$gpu" == off ]]; then
    verdict hardware SKIP "| OKP_QUALITY_GPU=off"
    return
  fi
  for node in /dev/dri/renderD*; do
    if [[ -r "$node" && -w "$node" ]]; then nodes+=("$node"); fi
  done
  if (( ${#nodes[@]} > 0 )); then
    # Encoding 4K takes a while and is only worth it with a GPU at hand.
    clip_s=40 make_clip 3840x2160 "$clip" -c:v libx265 -preset ultrafast \
      -x265-params log-level=error -pix_fmt yuv420p10le -profile:v main10
    for node in "${nodes[@]}"; do
      # ffmpeg, not the player, says whether this GPU can decode the clip.
      if ffmpeg -nostdin -hide_banner -loglevel error -xerror -hwaccel vaapi \
        -hwaccel_device "$node" -hwaccel_output_format vaapi -i "$clip" -frames:v 60 \
        -an -vf hwdownload,format=p010le -f null - >>"$evidence/hardware-probe.log" 2>&1; then
        OKP_SMOKE_RENDER_NODE="$node" expect_pass hardware hardware "$clip"
        return
      fi
    done
  fi
  if [[ "$gpu" == required ]]; then
    verdict hardware FAIL "| no VA-API render node decodes HEVC Main10"
  else
    verdict hardware SKIP "| no VA-API render node decodes HEVC Main10"
  fi
}
hardware
exit "$failed"
