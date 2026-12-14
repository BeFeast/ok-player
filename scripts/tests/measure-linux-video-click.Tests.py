#!/usr/bin/env python3
"""Exercise the click timing CLI with a controlled xdotool and player log."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


MEASURE = Path(__file__).resolve().parents[1] / "measure-linux-video-click.py"


class ClickTimingTests(unittest.TestCase):
    def measure(self, player_ns, delivery_s=0, log_delay_s=0):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / "app.log"
            log.write_text("interaction: video-single-click-committed t_ns=2 released_t_ns=1\n")
            tool = root / "xdotool"
            tool.write_text(f"""#!{sys.executable}
import sys, time
assert sys.argv[1:] == ["click", "1"]
time.sleep({delivery_s})
release = time.monotonic_ns()
commit = release + {player_ns}
time.sleep({log_delay_s})
with open({str(log)!r}, "a") as out:
    print("interaction: video-single-click-released", file=out)
    print(f"interaction: video-single-click-committed t_ns={{commit}} released_t_ns={{release}}", file=out)
""")
            tool.chmod(0o700)
            return subprocess.run(
                [sys.executable, "-I", str(MEASURE), str(log), "250"],
                env=dict(os.environ, PATH=str(root)),
                capture_output=True,
                text=True,
            )

    def test_slow_delivery_does_not_count_against_player(self):
        result = self.measure(4_000_000, delivery_s=0.3)
        self.assertEqual(result.returncode, 0, result.stderr)
        _, player_ms, input_ms, total_ms = map(int, result.stdout.split())
        self.assertEqual(player_ms, 4)
        self.assertGreaterEqual(input_ms, 300)
        self.assertEqual(total_ms, input_ms + player_ms)

    def test_delayed_log_delivery_does_not_count_against_player(self):
        result = self.measure(3_000_000, log_delay_s=0.3)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split()[1], "3")

    def test_old_double_click_delay_fails(self):
        result = self.measure(400_000_000)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("400 ms after the release", result.stderr)

    def test_limit_applies_before_rounding(self):
        self.assertEqual(self.measure(250_000_000).returncode, 0)
        result = self.measure(250_000_001)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("250.000001 ms", result.stderr)

    def test_reversed_stamps_are_rejected(self):
        result = self.measure(-1)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("predates", result.stderr)


if __name__ == "__main__":
    unittest.main()
