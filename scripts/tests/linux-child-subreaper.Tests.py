#!/usr/bin/env python3
"""scripts/run-linux-child-subreaper.py: the exit status, the cleanup and what it says when that fails."""
import os
from pathlib import Path
import signal
import subprocess
import sys
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "run-linux-child-subreaper.py"
# No test can make a process that outlives SIGKILL, so here the cleanup only gives up.
GIVES_UP = """
import importlib.util, sys
spec = importlib.util.spec_from_file_location("subreaper", sys.argv[1])
subreaper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(subreaper)
subreaper.drain_descendants = lambda *_: False
sys.argv[1:] = sys.argv[2:]
sys.exit(subreaper.main())
"""
LEAVES_ONE = ["bash", "-c", "sleep 61.25 >/dev/null 2>&1 & echo $!; exit 7"]
# The same, but only once it sleeps: while the disk is busy it can still be on its way from there, in
# state D and without its command line.
LEAVES_ONE_ASLEEP = ["bash", "-c", r"""
sleep 61.25 >/dev/null 2>&1 & echo $!
sleeps() { [[ $(tr '\0' ' ' </proc/$1/cmdline) == 'sleep 61.25 ' && $(cut -d' ' -f3 /proc/$1/stat) == S ]]; }
until sleeps $!; do sleep 0.02; done
exit 7"""]


def run(*command):
    return subprocess.run([sys.executable, "-B", *map(str, command)], text=True, capture_output=True, timeout=30)


class Subreaper(unittest.TestCase):
    def test_what_the_command_left_is_ended_and_its_status_stays(self):
        result = run(SCRIPT, *LEAVES_ONE)
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertFalse(Path(f"/proc/{int(result.stdout)}").exists())

    def test_a_process_that_stays_is_named_with_its_state(self):
        result = run("-c", GIVES_UP, SCRIPT, *LEAVES_ONE_ASLEEP)
        pid = int(result.stdout)
        try:
            self.assertEqual(result.returncode, 125)
            said = result.stderr.strip().splitlines()[-1]
            self.assertRegex(said, rf"^Failed to reap isolated session descendants: {pid} \[sleep 61\.25\] sleep=S:")
        finally:
            os.kill(pid, signal.SIGKILL)


if __name__ == "__main__":
    unittest.main()
