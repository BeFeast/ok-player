#!/usr/bin/env python3
"""Verdicts of scripts/presentation-playback-probe.py on synthetic logs."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

PROBE = Path(__file__).resolve().parents[1] / "presentation-playback-probe.py"
MS = 1_000_000


def playback(ns, pos):
    return {
        "event": "playback",
        "monotonic_ns": ns,
        "time_pos": pos,
        "speed": 1.0,
        "hwdec_current": None,
        "decoder_drops": 0,
        "vo_drops": 0,
    }


def present(ns, sequence):
    return {
        "event": "present",
        "monotonic_ns": ns,
        "sequence": sequence,
        "width": 640,
        "height": 360,
        "boundary": "gtk-glarea-render",
    }


class ProbeTests(unittest.TestCase):
    def run_probe(self, records, *args):
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "presentation.jsonl"
            log.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, "-I", str(PROBE), args[0], str(log), *args[1:]],
                capture_output=True,
                text=True,
                check=False,
            )
        return result.returncode, result.stdout.strip()

    def playing_then_paused(self):
        records = [{"event": "session", "schema_version": 1, "backend": "gtk-gl-area"}]
        for i in range(10):
            records += [playback((i + 1) * 200 * MS, 0.2 * i), present((i + 1) * 200 * MS + 1, i)]
        for i in range(5):
            records.append(playback((11 + i) * 200 * MS, 1.8))
        return records

    def test_ready_needs_moving_time_and_presented_frames(self):
        self.assertEqual(self.run_probe(self.playing_then_paused(), "ready"), (0, "gtk-gl-area"))
        still = [playback(i * 200 * MS, 0.0) for i in range(10)]
        self.assertEqual(self.run_probe(still, "ready")[0], 1)
        no_frames = [playback(i * 200 * MS, 0.2 * i) for i in range(10)]
        self.assertEqual(self.run_probe(no_frames, "ready")[0], 1)
        self.assertEqual(self.run_probe([], "ready")[0], 1)

    def test_frozen_only_when_time_stops_for_the_whole_span(self):
        records = self.playing_then_paused()
        self.assertEqual(self.run_probe(records, "frozen", str(2100 * MS), "600")[0], 0)
        self.assertEqual(self.run_probe(records, "frozen", "0", "600")[0], 1)
        # Too short a span is "not yet", never a pass.
        self.assertEqual(self.run_probe(records, "frozen", str(2900 * MS), "600")[0], 1)

    def test_advancing_only_when_time_moves(self):
        records = self.playing_then_paused()
        self.assertEqual(self.run_probe(records, "advancing", "0", "0.4")[0], 0)
        self.assertEqual(self.run_probe(records, "advancing", str(2100 * MS), "0.4")[0], 1)

    def test_a_partial_trailing_line_is_ignored(self):
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "presentation.jsonl"
            text = "".join(json.dumps(r) + "\n" for r in self.playing_then_paused())
            log.write_text(text + '{"event": "play', encoding="utf-8")
            result = subprocess.run(
                [sys.executable, "-I", str(PROBE), "ready", str(log)],
                capture_output=True,
                text=True,
                check=False,
            )
        self.assertEqual(result.returncode, 0)

    def test_usage_error(self):
        self.assertEqual(self.run_probe([], "unknown")[0], 2)


if __name__ == "__main__":
    unittest.main()
