#!/usr/bin/env python3
"""Read playback progress from an OKP_PRESENT_LOG presentation evidence log.

Display-backed smokes use it to wait until the player is really playing before
they send input, and to prove that a pause froze `time_pos` and a resume moved
it again, without sampling pixels (#1182). The log is JSON lines written by the
player's presentation recorder; every record carries CLOCK_MONOTONIC
`monotonic_ns`, the same clock as the player's `t_ns` interaction stamps.

  ready LOG                 exit 0 once time_pos advanced >= 0.5 s and frames
                            were presented after it; prints the backend
  frozen LOG FROM_NS SPAN_MS
                            exit 0 when playback records from FROM_NS cover at
                            least SPAN_MS and time_pos did not move
  advancing LOG FROM_NS MIN_S
                            exit 0 when time_pos moved by at least MIN_S
                            seconds in records from FROM_NS

Exit 1 means "not (yet)"; the caller owns the waiting. Exit 2 is a usage error.
"""
import json
import sys

FRAME_EVENTS = {"present", "compositor-presented"}
STILL_TOLERANCE_S = 0.05


def records(path):
    try:
        with open(path, encoding="utf-8") as log:
            lines = log.readlines()
    except FileNotFoundError:
        return []
    parsed = []
    for line in lines:
        try:
            parsed.append(json.loads(line))
        except json.JSONDecodeError:
            # The writer may be mid-line; the next read sees the whole record.
            continue
    return parsed


def backend(log):
    chosen = None
    for record in log:
        if record.get("event") in {"session", "backend-selected"}:
            chosen = record.get("backend")
    return chosen


def positions(log, from_ns=0):
    return [
        (record["monotonic_ns"], record["time_pos"])
        for record in log
        if record.get("event") == "playback"
        and record.get("time_pos") is not None
        and record.get("monotonic_ns", 0) >= from_ns
    ]


def ready(log):
    points = positions(log)
    if not points:
        return False
    first_ns, first_pos = points[0]
    moving_since = next((ns for ns, pos in points if pos - first_pos >= 0.5), None)
    if moving_since is None:
        return False
    frames = sum(
        1
        for record in log
        if record.get("event") in FRAME_EVENTS and record.get("monotonic_ns", 0) >= moving_since
    )
    return frames >= 3


def frozen(log, from_ns, span_ms):
    points = positions(log, from_ns)
    if len(points) < 2 or (points[-1][0] - points[0][0]) < span_ms * 1_000_000:
        return False, points
    values = [pos for _, pos in points]
    return max(values) - min(values) <= STILL_TOLERANCE_S, points


def advancing(log, from_ns, min_s):
    points = positions(log, from_ns)
    return len(points) >= 2 and points[-1][1] - points[0][1] >= min_s, points


def describe(points):
    return " ".join(f"{pos:.3f}@{ns}" for ns, pos in points[-6:])


def main(argv):
    if len(argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    command, path = argv[1], argv[2]
    log = records(path)
    if command == "ready" and len(argv) == 3:
        if ready(log):
            print(backend(log) or "unknown")
            return 0
        return 1
    if command == "frozen" and len(argv) == 5:
        still, points = frozen(log, int(argv[3]), int(argv[4]))
        print(describe(points))
        return 0 if still else 1
    if command == "advancing" and len(argv) == 5:
        moving, points = advancing(log, int(argv[3]), float(argv[4]))
        print(describe(points))
        return 0 if moving else 1
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
