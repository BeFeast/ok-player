#!/usr/bin/env python3
"""Check a 1080p Long Orchard return recording, from the saved picture through playback.

Usage: verify-return-frame.py early.mov START END
Use seconds from the recording. Start after Play on the saved frame, end after
the movie has resumed. The fixture has a yellow bar left of center. The dark
Opening video panel covers its lower half even when the movie is already visible.
"""
import subprocess
import sys


def check(movie, start, end):
    if not 0 <= start < end:
        sys.exit("Expected 0 <= START < END")
    # Sample the yellow bar above and inside the left edge of the panel,
    # clear of its text. Keep every frame, including variable-rate recordings.
    data = subprocess.check_output([
        "ffmpeg", "-v", "error", "-threads", "1", "-filter_threads", "1",
        "-i", movie,
        "-vf", f"trim=start={start}:end={end},settb=1/30,setpts=N,crop=32:240:800:300,scale=1:12:flags=area,format=gray",
        "-fps_mode", "passthrough", "-f", "rawvideo", "-",
    ])
    if not data or len(data) % 12:
        sys.exit("No complete samples")
    covered = missing = 0
    for i in range(0, len(data), 12):
        above, inside = data[i + 1], data[i + 9]
        if above < 150:
            missing += 1
        elif inside < above * 0.55:
            covered += 1
    print(f"{len(data) // 12} frames, {covered} with panel, {missing} missing reference bar")
    if covered or missing:
        sys.exit(1)


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    check(sys.argv[1], float(sys.argv[2]), float(sys.argv[3]))
