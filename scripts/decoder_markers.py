#!/usr/bin/env python3
"""Parse machine-readable okp-decoder markers from an OK Player session log.

The GTK shell emits stable stderr lines owned by okp-core::playback_failure:
  - `okp-decoder: notice ...` for a non-fatal runtime decoder warning
  - `okp-decoder: fatal ...`  for a libmpv-confirmed fatal decoder verdict

Exit codes:
  0 - no fatal decoder markers observed (runtime notices are permitted and counted)
  2 - invalid CLI usage or missing log file
  3 - one or more fatal decoder markers detected
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

NOTICE_PREFIX = "okp-decoder: notice"
FATAL_PREFIX = "okp-decoder: fatal"
FATAL_EXIT_CODE = 3


def _matches_prefix(line: str, prefix: str) -> bool:
    if not line.startswith(prefix):
        return False
    rest = line[len(prefix) :]
    return rest == "" or rest[0].isspace()


def parse_decoder_markers(text: str) -> dict[str, int | str]:
    notice_count = 0
    fatal_count = 0
    for line in text.splitlines():
        trimmed = line.lstrip()
        if _matches_prefix(trimmed, NOTICE_PREFIX):
            notice_count += 1
        elif _matches_prefix(trimmed, FATAL_PREFIX):
            fatal_count += 1
    return {
        "notice_count": notice_count,
        "fatal_count": fatal_count,
        "status": "fail" if fatal_count > 0 else "pass",
    }


def main(argv: list[str]) -> int:
    args = argv[1:]
    as_json = False
    if "--json" in args:
        as_json = True
        args = [arg for arg in args if arg != "--json"]
    if len(args) != 1:
        print("usage: decoder_markers.py <log-file> [--json]", file=sys.stderr)
        return 2

    log_path = Path(args[0])
    if not log_path.is_file():
        print(f"decoder_markers.py: log file not found: {log_path}", file=sys.stderr)
        return 2

    result = parse_decoder_markers(log_path.read_text(errors="replace"))
    if as_json:
        print(json.dumps(result, sort_keys=True))
    else:
        print(f"notice_count={result['notice_count']}")
        print(f"fatal_count={result['fatal_count']}")
        print(f"status={result['status']}")

    if int(result["fatal_count"]) > 0:
        print(
            f"Fatal decoder marker detected in {log_path}: "
            f"fatal_count={result['fatal_count']} notice_count={result['notice_count']}",
            file=sys.stderr,
        )
        return FATAL_EXIT_CODE
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
