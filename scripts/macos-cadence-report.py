#!/usr/bin/env python3
"""Summarize an OK Player macOS cadence log (OKP_CADENCE_LOG) over one window.

Run the installed app on a real file with the log enabled, for example:

    log=$(mktemp -t okp-cadence)
    open -n -a "OK Player" --env OKP_CADENCE_LOG="$log" --env OKP_CADENCE_STATISTICS=1 \
        clip.mp4 --args --start-muted
    sleep 30; osascript -e 'quit app "OK Player"'
    python3 scripts/macos-cadence-report.py "$log" --source-fps 59.94006

The window starts at the first playing sample at or after --warmup seconds of
media and ends at the first sample --window seconds of wall clock later. It
passes with no VO or decoder drop growth and presented FPS and playback clock
within --tolerance of the source rate (#1000).
"""
import argparse
import json
from pathlib import Path
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--source-fps", type=float, required=True)
    parser.add_argument("--warmup", type=float, default=3.0, help="media seconds skipped first (default 3)")
    parser.add_argument("--window", type=float, default=15.0, help="wall-clock seconds measured (default 15)")
    parser.add_argument("--tolerance", type=float, default=0.01, help="relative FPS and clock tolerance")
    args = parser.parse_args()

    samples = []
    for line in args.log.read_text().splitlines():
        try:
            samples.append(json.loads(line))
        except ValueError:
            pass
    playing = [s for s in samples
               if s.get("status") == "playing" and s.get("time_pos") is not None and "vo_drops" in s]
    start = next((s for s in playing if s["time_pos"] >= args.warmup), None)
    end = start and next((s for s in playing if s["uptime"] - start["uptime"] >= args.window), None)
    if not start or not end:
        print(f"No complete {args.window:g} s playing window in {len(samples)} samples", file=sys.stderr)
        return 2
    elapsed = end["uptime"] - start["uptime"]
    report = {
        "window_media_seconds": [round(start["time_pos"], 3), round(end["time_pos"], 3)],
        "window_seconds": round(elapsed, 3),
        "presented_frames": end["presented_frames"] - start["presented_frames"],
        "presented_fps": round((end["presented_frames"] - start["presented_frames"]) / elapsed, 3),
        "source_fps": args.source_fps,
        "playback_rate": round((end["time_pos"] - start["time_pos"]) / elapsed, 4),
        "vo_drops": [start["vo_drops"], end["vo_drops"]],
        "decoder_drops": [start.get("decoder_drops"), end.get("decoder_drops")],
        "hwdec": end.get("hwdec"),
        "video_output": end.get("video_output"),
        "statistics_open": end.get("statistics_open"),
        "screen_max_fps": end.get("screen_max_fps"),
    }
    failures = []
    if end["vo_drops"] != start["vo_drops"]:
        failures.append("VO drops grew")
    if end.get("decoder_drops") != start.get("decoder_drops"):
        failures.append("decoder drops grew")
    if abs(report["presented_fps"] / args.source_fps - 1) > args.tolerance:
        failures.append("presented FPS outside tolerance")
    if abs(report["playback_rate"] - 1) > args.tolerance:
        failures.append("playback clock outside tolerance")
    report["verdict"] = "pass" if not failures else "fail: " + ", ".join(failures)
    print(json.dumps(report, indent=2))
    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
