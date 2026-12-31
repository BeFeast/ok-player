#!/usr/bin/env python3
"""scripts/smoke-linux-open-after-close.py on a slow machine: a second try, and who was slow."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "smoke-linux-open-after-close.py"
spec = importlib.util.spec_from_file_location("smoke", SCRIPT)
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)


class SlowMachine(unittest.TestCase):
    def test_a_second_try_has_a_directory_of_its_own_and_the_logs_of_the_first_stay(self):
        with tempfile.TemporaryDirectory() as folder:
            given = Path(folder) / "open-after-close"
            for name in ["open-after-close", "open-after-close-2", "open-after-close-3"]:
                directory = smoke.free_directory(given)
                self.assertEqual(directory, Path(folder) / name)
                directory.mkdir()
                (directory / "old.log").write_text(name)
            logs = sorted(path.read_text() for path in Path(folder).glob("*/old.log"))
            self.assertEqual(logs, ["open-after-close", "open-after-close-2", "open-after-close-3"])

    def test_the_disk_is_measured_from_the_real_flush(self):
        began = "queue flush held for one second\nqueue flush reached the disk at 100.250\n"
        self.assertAlmostEqual(smoke.disk_took(began + "queue flush completed at 100.750\n", 109.0), 0.5)
        # The player ended while the disk was still at it.
        self.assertAlmostEqual(smoke.disk_took(began, 100.65), 0.4)
        # It did not even wait for the flush to begin: no disk is to blame.
        self.assertIsNone(smoke.disk_took("queue flush held for one second\n", 100.65))


if __name__ == "__main__":
    unittest.main()
