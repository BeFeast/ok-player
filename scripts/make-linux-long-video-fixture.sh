#!/usr/bin/env bash
# Write a plain H.264 test video for display-backed smokes that need playback
# to keep running through their whole interaction script (#1182).
#
#   make-linux-long-video-fixture.sh OUTPUT.mkv [SECONDS]
#
# The shared subtest.mkv has only 3 s of video, so a smoke that clicks for
# longer than that ends up on Welcome. Put OUTPUT in a folder of its own: no
# subtitle or other sidecar should sit next to it.
set -euo pipefail

output="${1:?usage: make-linux-long-video-fixture.sh OUTPUT.mkv [SECONDS]}"
seconds="${2:-120}"
[[ "$seconds" =~ ^[1-9][0-9]*$ ]] || { echo "SECONDS must be a positive integer: $seconds" >&2; exit 64; }
command -v ffmpeg >/dev/null 2>&1 || { echo "Missing required tool: ffmpeg" >&2; exit 127; }

mkdir -p "$(dirname "$output")"
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "testsrc2=s=320x180:r=25:d=${seconds}" \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 25 "$output"
[[ -s "$output" ]] || { echo "Could not generate the media fixture: $output" >&2; exit 1; }
