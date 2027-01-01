#!/usr/bin/env python3
"""scripts/run-linux-child-subreaper.py: the exit status, the cleanup and what it says when that fails."""
import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "run-linux-child-subreaper.py"
SPEC = importlib.util.spec_from_file_location("subreaper", SCRIPT)
subreaper = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(subreaper)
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
    def drain_after_kill(self, states, exits_at):
        now = 0.0

        def sleep(seconds):
            nonlocal now
            now += seconds

        def pids(_):
            return list(states) if now < exits_at else []

        def read_stat(path, *args, **kwargs):
            pid = int(path.parents[2].name)
            tid = int(path.parent.name)
            state = states[pid][tid - pid]
            return f"{tid} (worker ) name) {state} 1"

        def threads(path, _):
            pid = int(path.name)
            return [path / "task" / str(pid + i) for i in range(len(states[pid]))]

        with (
            patch.object(subreaper.time, "monotonic", lambda: now),
            patch.object(subreaper.time, "sleep", sleep),
            patch.object(subreaper, "descendant_pids", pids),
            patch.object(subreaper, "reap_exited_children"),
            patch.object(subreaper.os, "kill"),
            patch.object(Path, "glob", threads),
            patch.object(Path, "read_text", read_stat),
        ):
            success = subreaper.drain_descendants(1, signal.SIGKILL, 2.0)
        return success, now

    def test_killed_process_waiting_in_kernel_can_exit_after_two_seconds(self):
        success, elapsed = self.drain_after_kill({97: "SD"}, exits_at=12.0)
        self.assertTrue(success, f"gave up after {elapsed:.2f}s with a thread still in D")
        self.assertAlmostEqual(elapsed, 12.0, delta=0.021)

    def test_killed_process_waiting_in_kernel_has_a_hard_limit(self):
        success, elapsed = self.drain_after_kill({97: "D"}, exits_at=31.0)
        self.assertFalse(success)
        self.assertAlmostEqual(elapsed, 30.0, delta=0.021)

    def test_sleeping_process_still_fails_after_two_seconds_even_with_a_d_peer(self):
        for states in ({97: "S"}, {97: "D", 98: "S"}):
            with self.subTest(states=states):
                success, elapsed = self.drain_after_kill(states, exits_at=12.0)
                self.assertFalse(success)
                self.assertAlmostEqual(elapsed, 2.0, delta=0.021)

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
