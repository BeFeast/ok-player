#!/usr/bin/env python3
"""Send one click and measure the matching GTK release and mpv submission."""

import argparse
import subprocess
import time


NS_PER_MS = 1_000_000
COMMIT = ["interaction:", "video-single-click-committed"]


def measure(log):
    # Ignore earlier clicks. Both stamps on the new commit line come from the
    # player's CLOCK_MONOTONIC, the same clock Python uses on Linux.
    log.seek(0, 2)
    started = time.monotonic_ns()
    subprocess.run(["xdotool", "click", "1"], check=True, timeout=10)
    deadline = time.monotonic() + 5
    pending = ""
    while time.monotonic() < deadline:
        pending += log.readline()
        if not pending.endswith("\n"):
            time.sleep(0.05)
            continue
        line, pending = pending, ""
        parts = line.split()
        if parts[:2] != COMMIT:
            continue
        fields = dict(item.split("=", 1) for item in parts[2:] if "=" in item)
        try:
            released = int(fields["released_t_ns"])
            committed = int(fields["t_ns"])
        except (KeyError, ValueError):
            raise SystemExit("Missing or invalid click timestamps")
        if committed < released:
            raise SystemExit("Click commit predates its release")
        if released >= started:
            return started, released, committed
    raise SystemExit("No new play/pause commit after the click")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log")
    parser.add_argument("limit_ms", type=int)
    args = parser.parse_args()
    with open(args.log, encoding="utf-8", errors="replace") as log:
        started, released, committed = measure(log)
    # Only the release-to-submit interval is subject to the player's budget.
    # Keep X/GTK delivery and end-to-end latency visible in both smoke reports.
    player_ns = committed - released
    input_ms = (released - started) // NS_PER_MS
    total_ms = (committed - started) // NS_PER_MS
    if player_ns > args.limit_ms * NS_PER_MS:
        elapsed = f"{player_ns / NS_PER_MS:.6f}".rstrip("0").rstrip(".")
        raise SystemExit(
            f"single click committed play/pause {elapsed} ms after the release "
            f"(limit {args.limit_ms} ms; input {input_ms} ms, end-to-end {total_ms} ms)"
        )
    print(committed, player_ns // NS_PER_MS, input_ms, total_ms)


if __name__ == "__main__":
    main()
