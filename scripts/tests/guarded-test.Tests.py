#!/usr/bin/env python3
"""The guard of the tests on a Mac ends a test with all that comes from it.

Uses a small program of its own that starts another one without a parent. macOS only.
"""
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

GUARD = Path(__file__).resolve().parents[1] / 'guarded-test.py'
PROGRAM = r'''
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
/* MODE MB SECONDS: the child without a parent stays for 30 seconds, this one for SECONDS. */
int main(int n, char **a) {
  size_t mb = strtoul(a[2], 0, 10);
  if (fork() == 0) {
    if (!strcmp(a[1], "session")) setsid();
    if (fork() == 0) {
      while (getppid() != 1) usleep(1000);
      printf("%d\n", getpid()); fflush(stdout);
      for (size_t i = 0; i < mb; i++) {
        char *p = malloc(1 << 20);
        for (size_t k = 0; k < 1 << 20; k += 8) *(size_t *)(p + k) = i * 7919 + k;
      }
      sleep(30);
    }
    _exit(0);
  }
  printf("%d\n", getpid()); fflush(stdout);
  sleep(atoi(a[3]));
  return 0;
}
'''


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


@unittest.skipUnless(sys.platform == 'darwin', 'the guard is for macOS')
class GuardedTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.folder = tempfile.TemporaryDirectory(prefix='okp-guarded-test-')
        cls.program = os.path.join(cls.folder.name, 'orphans')
        source = cls.program + '.c'
        Path(source).write_text(PROGRAM)
        subprocess.run(['/usr/bin/clang', '-o', cls.program, source], check=True)

    @classmethod
    def tearDownClass(cls):
        cls.folder.cleanup()

    def start(self, *options, command):
        self.log = os.path.join(self.folder.name, self.id() + '.log')
        return subprocess.Popen([sys.executable, '-I', str(GUARD), '--start-free', '0', '--stop-free', '0', *options,
                                 '--log', self.log, '--', *command], stderr=subprocess.PIPE, text=True)

    def programs(self):
        """Both programs, once they run."""
        end = time.monotonic() + 10
        while time.monotonic() < end:
            lines = Path(self.log).read_text().split('\n') if os.path.exists(self.log) else []
            pids = [int(line) for line in lines if line.isdigit()]
            if len(pids) == 2:
                return pids
            time.sleep(0.05)
        self.fail('the program did not start')

    def ends(self, guard, code, said):
        pids = self.programs()
        message = guard.communicate(timeout=30)[1]
        self.assertIn(said, message)
        self.assertEqual(guard.returncode, code, message)
        self.assertEqual([pid for pid in pids if alive(pid)], [], message)

    def test_a_child_without_a_parent_that_takes_too_much_memory(self):
        for mode in ('group', 'session'):
            with self.subTest(mode):
                guard = self.start('--memory-mb', '200', '--seconds', '15', command=[self.program, mode, '300', '30'])
                self.ends(guard, 99, 'of memory, 200 allowed')
                os.remove(self.log)

    def test_a_test_that_does_not_end(self):
        self.ends(self.start('--seconds', '1', command=[self.program, 'session', '1', '30']), 99, 'longer than 1 s')

    def test_a_child_that_outlives_its_test(self):
        self.ends(self.start(command=[self.program, 'session', '1', '1']), 0, 'exit 0; ended orphans')

    def test_a_disk_that_runs_low(self):
        guard = self.start('--stop-free', '1000000', command=[self.program, 'session', '1', '30'])
        message = guard.communicate(timeout=30)[1]
        self.assertEqual(guard.returncode, 99)
        self.assertIn('GiB free on the disk', message)

    def test_nothing_starts_on_a_full_disk(self):
        guard = self.start('--start-free', '1000000', command=[self.program, 'session', '1', '30'])
        self.assertIn('not started', guard.communicate(timeout=30)[1])
        self.assertEqual(guard.returncode, 96)
        self.assertFalse(os.path.exists(self.log))

    def test_the_guard_ends_with_whoever_started_it(self):
        for number in (signal.SIGTERM, signal.SIGKILL):
            with self.subTest(number.name):
                guard = self.start(command=[self.program, 'session', '1', '30'])
                pids = self.programs()
                guard.send_signal(number)
                guard.wait(timeout=30)
                end = time.monotonic() + 10
                while any(map(alive, pids)) and time.monotonic() < end:
                    time.sleep(0.05)
                self.assertEqual([pid for pid in pids if alive(pid)], [])
                guard.stderr.close()
                os.remove(self.log)

    def test_a_guard_that_dies_takes_the_test_with_it(self):
        guard = self.start(command=[self.program, 'session', '1', '30'])
        self.programs()
        inner = subprocess.run(['/usr/bin/pgrep', '-P', str(guard.pid)], capture_output=True, text=True).stdout.split()
        self.assertEqual(len(inner), 1)
        os.kill(int(inner[0]), signal.SIGKILL)
        self.ends(guard, 97, 'ended by the caller')

    def test_the_exit_code_of_the_test(self):
        for code in (0, 5):
            guard = self.start(command=['/bin/sh', '-c', f'exit {code}'])
            self.assertIn('nobody is left', guard.communicate(timeout=30)[1])
            self.assertEqual(guard.returncode, code)


if __name__ == '__main__':
    unittest.main()
