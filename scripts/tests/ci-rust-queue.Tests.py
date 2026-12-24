#!/usr/bin/env python3
"""The build queue path of the required Linux check, run against a stand-in client.

Nothing here compiles Rust: build-slot, cargo and the system tools are small scripts.
"""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
HEAD = subprocess.run(["git", "-C", SCRIPTS, "rev-parse", "HEAD"], check=True, text=True,
                      stdout=subprocess.PIPE).stdout.strip()

spec = importlib.util.spec_from_file_location("rust_queue", SCRIPTS / "ci-rust-queue.py")
rust_queue = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rust_queue)

# Plays one task from $FAKE/plan.json: prints its log, writes its receipt, exits.
CLIENT = f"""#!{sys.executable}
import json, os, pathlib, signal, sys, time
fake = pathlib.Path(os.environ["FAKE"])
task = sys.argv[-1]
plan = json.loads((fake / "plan.json").read_text())[task]
(fake / (task + ".call")).write_text(json.dumps([sys.argv[1:], dict(os.environ)]))
def withdraw(number, frame):
    time.sleep(0.3)
    (fake / (task + ".withdrawn")).write_text("")
    sys.exit(143)
signal.signal(signal.SIGTERM, withdraw)
if plan.get("meet"):
    (fake / (task + ".here")).write_text("")
    limit = time.time() + 10
    while len(list(fake.glob("*.here"))) < 2:
        if time.time() > limit:
            sys.exit(99)
        time.sleep(0.02)
if plan.get("hang"):
    (fake / (task + ".hanging")).write_text("")
    time.sleep(60)
print(plan.get("log", ""), flush=True)
if plan.get("receipt") is not None:
    pathlib.Path(sys.argv[sys.argv.index("--receipt") + 1]).write_text(plan["receipt"])
sys.exit(plan["exit"])
"""


def played(task, code=0, log="", **receipt):
    """A task that ran to its end with this exit code."""
    return {"exit": code, "receipt": json.dumps({"exit": code, "oom_kill": 0, **receipt}),
            "log": f"okp-queue-task: {task} started\n{log}\n"
                   f"okp-queue-task: {task} finished exit={code}"}


GOOD_CLIPPY = played("clippy")
GOOD_TESTS = played("tests", log="test a::b ... ok\ntest result: ok. 3 passed; 0 failed")


class Bench(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()

    def program(self, name, body, directory=None):
        path = (directory or self.bin) / name
        path.write_text(body)
        path.chmod(0o755)


class Queue(Bench):
    def start(self, clippy=GOOD_CLIPPY, tests=GOOD_TESTS, client=True):
        if client:
            self.program("build-slot", CLIENT)
        (self.root / "plan.json").write_text(json.dumps({"clippy": clippy, "tests": tests}))
        path = f"{self.bin}:{os.environ['PATH']}"
        process = subprocess.Popen(
            [sys.executable, "-B", SCRIPTS / "ci-rust-queue.py"], text=True,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            env={**os.environ, "PATH": path, "FAKE": str(self.root), "GITHUB_RUN_ID": "42",
                 "FORGEJO_TOKEN": "hidden", "ACTIONS_RUNTIME_TOKEN": "hidden",
                 "CARGO_BUILD_JOBS": "4"})
        self.addCleanup(process.stdout.close)
        return process

    def play(self, **plans):
        process = self.start(**plans)
        output, _ = process.communicate(timeout=30)
        return process.returncode, output

    def assert_infrastructure(self, words, **plans):
        code, output = self.play(**plans)
        self.assertEqual(code, 75, output)
        self.assertIn("INFRASTRUCTURE, not a test failure", output)
        self.assertRegex(output, words)
        self.assertNotIn("FAILED (", output)

    def test_green_needs_both_tasks(self):
        code, output = self.play()
        self.assertEqual(code, 0, output)
        self.assertIn("test result: ok. 3 passed", output)

    def test_failed_test_is_red_and_named_after_the_logs(self):
        log = "test a::good ... ok\ntest a::bad ... FAILED\ntest result: FAILED. 1 passed; 1 failed"
        code, output = self.play(tests=played("tests", 101, log))
        self.assertEqual(code, 1)
        self.assertIn("a::bad", output.rsplit("::endgroup::", 1)[1])
        self.assertNotIn("a::good", output.rsplit("::endgroup::", 1)[1])
        self.assertNotIn("INFRASTRUCTURE", output)

    def test_failed_clippy_is_red_with_its_error(self):
        log = "\x1b[31merror\x1b[0m: unused variable: `x`\n   --> crates/a/src/lib.rs:3:5"
        code, output = self.play(clippy=played("clippy", 101, log))
        self.assertEqual(code, 1)
        self.assertIn("unused variable: `x` --> crates/a/src/lib.rs:3:5",
                      output.rsplit("::endgroup::", 1)[1])

    def test_failure_is_not_hidden_by_infrastructure_in_the_other_task(self):
        self.assertEqual(self.play(clippy={"exit": 75}, tests=played("tests", 101))[0], 1)

    def verdict(self, plan):
        """The decision about one task alone, without starting a client."""
        try:
            receipt = json.loads(plan.get("receipt") or "")
        except ValueError:
            receipt = None
        return rust_queue.classify("tests", plan["exit"], plan.get("log", ""), receipt)

    def test_no_free_machine_is_infrastructure(self):
        self.assert_infrastructure("no free machine", tests={"exit": 75})

    def test_timeout_and_lost_connection_are_infrastructure(self):
        for code, words in ((75, "no free machine"), (124, "time limit"), (255, "connection")):
            state, reason = self.verdict({"exit": code})
            self.assertEqual(state, "infrastructure")
            self.assertIn(words, reason)
        # The same codes after the queue had started the task: still not the tests' word.
        started = {"exit": 124, "receipt": '{"exit": 124, "oom_kill": 0}',
                   "log": "okp-queue-task: tests started\ntest a::b ... ok"}
        self.assertEqual(self.verdict(started)[0], "infrastructure")

    def test_exit_zero_without_a_usable_receipt_is_not_green(self):
        self.assertEqual(self.verdict(GOOD_TESTS)[0], "passed")
        for receipt in ("", "[]", '{"exit": 1, "oom_kill": 0}', '{"oom_kill": 0}', '{"exit": 0}'):
            state, reason = self.verdict({**GOOD_TESTS, "receipt": receipt})
            self.assertEqual(state, "infrastructure", receipt)
            self.assertIn("receipt", reason)
        self.assert_infrastructure("receipt", tests={**GOOD_TESTS, "receipt": None})

    def test_exit_zero_without_test_results_is_not_green(self):
        self.assertEqual(self.verdict(played("tests"))[0], "infrastructure")
        empty = played("tests", log="test result: ok. 0 passed; 0 failed")
        self.assert_infrastructure("without any passed test", tests=empty)

    def test_exit_zero_without_the_end_of_the_task_is_not_green(self):
        cut = {**GOOD_TESTS, "log": GOOD_TESTS["log"].rsplit("\n", 1)[0]}
        self.assert_infrastructure("did not run to its end", tests=cut)

    def test_failed_result_with_exit_zero_is_red(self):
        log = "test a::bad ... FAILED\ntest result: FAILED. 1 passed; 1 failed"
        code, output = self.play(tests=played("tests", log=log))
        self.assertEqual(code, 1, output)

    def test_out_of_memory_is_infrastructure(self):
        self.assert_infrastructure("out of memory", clippy=played("clippy", 101, oom_kill=1))

    def test_missing_programs_are_listed_at_the_end(self):
        log = ("This machine cannot run the check. Missing:\n  - gio (libglib2.0-bin)\n"
               "  - Xvfb (xvfb)\nokp-queue-task: tests not started")
        plan = {"exit": 78, "receipt": '{"exit": 78, "oom_kill": 0}', "log": log}
        code, output = self.play(tests=plan)
        self.assertEqual(code, 75)
        self.assertIn("  - gio (libglib2.0-bin)\n  - Xvfb (xvfb)",
                      output.rsplit("::endgroup::", 1)[1])

    def test_missing_client_is_infrastructure(self):
        self.program("git", f"#!/bin/sh\necho {HEAD}\n")
        os_path = os.environ["PATH"]
        self.addCleanup(os.environ.__setitem__, "PATH", os_path)
        os.environ["PATH"] = str(self.bin)
        self.assert_infrastructure("did not start", client=False)

    def test_tasks_run_at_the_same_time_on_this_commit_without_secrets(self):
        code, output = self.play(clippy={**GOOD_CLIPPY, "meet": True},
                                 tests={**GOOD_TESTS, "meet": True})
        self.assertEqual(code, 0, output)
        labels = set()
        for task in ("clippy", "tests"):
            arguments, environment = json.loads((self.root / f"{task}.call").read_text())
            options = dict(zip(arguments[1:], arguments[2:]))
            self.assertEqual(arguments[0], "run")
            self.assertEqual(options["--project"], "ok-player")
            self.assertEqual(options["--source-rev"], HEAD)
            self.assertEqual(arguments[arguments.index("--"):],
                             ["--", "bash", "scripts/ci-rust-queue-task.sh", task])
            self.assertNotIn("hidden", environment.values())
            self.assertNotIn("CARGO_BUILD_JOBS", environment)
            labels.add(options["--label"])
        self.assertEqual(labels, {"ci-42-clippy", "ci-42-tests"})

    def cancel(self, number):
        process = self.start(clippy={"hang": True}, tests={"hang": True})
        self.wait_for("*.hanging")
        process.send_signal(number)
        output, _ = process.communicate(timeout=30)
        return process.returncode, output

    def wait_for(self, pattern):
        limit = time.monotonic() + 10
        while len(list(self.root.glob(pattern))) < 2:
            self.assertLess(time.monotonic(), limit, f"no two {pattern}")
            time.sleep(0.02)

    def test_cancelled_job_withdraws_both_tasks(self):
        code, output = self.cancel(signal.SIGTERM)
        self.assertEqual(code, 143, output)
        self.assertIn("Cancelled", output)
        # Already done when the job ends: the runner may kill what is left after that.
        self.assertEqual(len(list(self.root.glob("*.withdrawn"))), 2)

    def test_killed_job_still_tells_both_clients(self):
        self.assertEqual(self.cancel(signal.SIGKILL)[0], -signal.SIGKILL)
        self.wait_for("*.withdrawn")


class Task(Bench):
    """ci-rust-queue-task.sh around stand-ins for the two scripts it calls."""

    def run_task(self, requirements, check):
        scripts = self.root / "scripts"
        scripts.mkdir()
        shutil.copy(SCRIPTS / "ci-rust-queue-task.sh", scripts)
        self.program("ci-rust-requirements.sh", f"#!/bin/sh\n{requirements}\n", scripts)
        self.program("ci-rust-check.sh", f"#!/bin/sh\n{check}\n", scripts)
        return subprocess.run(
            ["bash", scripts / "ci-rust-queue-task.sh", "tests"], text=True, capture_output=True,
            env={**os.environ, "RUSTUP_TOOLCHAIN": "1.96.1", "DISPLAY": ":0"})

    def test_toolchain_of_the_job_replaces_the_one_of_the_queue(self):
        result = self.run_task("exit 0", 'echo "with $1 $RUSTUP_TOOLCHAIN [$DISPLAY] $OKP_MANAGED_TOOLS"')
        self.assertEqual(result.returncode, 0)
        self.assertIn("with tests 1.98.1 [] off", result.stdout)
        self.assertTrue(result.stdout.endswith("okp-queue-task: tests finished exit=0\n"))

    def test_exit_code_of_the_tests_survives(self):
        result = self.run_task("exit 0", "exit 101")
        self.assertEqual(result.returncode, 101)
        self.assertIn("finished exit=101", result.stdout)

    def test_missing_programs_stop_the_task_before_cargo(self):
        result = self.run_task("echo 'Missing: gio' >&2; exit 78", "echo compiled")
        self.assertEqual(result.returncode, 78)
        self.assertIn("Missing: gio", result.stdout)
        self.assertNotIn("compiled", result.stdout)
        self.assertNotIn("finished", result.stdout)


class Requirements(Bench):
    def check(self, scope="workspace"):
        return subprocess.run([shutil.which("bash"), SCRIPTS / "ci-rust-requirements.sh", scope],
                              env={"PATH": str(self.bin)}, text=True, capture_output=True)

    def table(self, scope="workspace"):
        """Every requirement of an empty machine as (probe, package)."""
        lines = self.check(scope).stderr.splitlines()[1:]
        return [line.removeprefix("  - ").rstrip(")").split(" (", 1) for line in lines]

    def furnish(self, version="1.98.1"):
        for probe, _ in self.table():
            if "," not in probe and "=" not in probe and " " not in probe:
                self.program(probe.split("|")[0], "#!/bin/sh\nexit 0\n")
        self.program("python3", "#!/bin/sh\nexit 0\n")
        for tool in ("cargo", "rustc"):
            self.program(tool, f"#!/bin/sh\necho '{tool} {version} (abc 2026-01-01)'\n")

    def test_everything_missing_is_reported_at_once(self):
        result = self.check()
        self.assertEqual(result.returncode, 78)
        for name in ("gio", "xdg-mime", "xdg-open", "ffmpeg", "dbus-daemon", "Xvfb", "gtk4"):
            self.assertIn(f"  - {name} (", result.stderr)

    def test_complete_machine_passes(self):
        self.furnish()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_one_absent_tool_is_enough_to_stop(self):
        self.furnish()
        for name in ("gio", "xdg-mime", "xdg-open", "ffmpeg", "xauth"):
            (self.bin / name).rename(self.root / name)
            result = self.check()
            (self.root / name).rename(self.bin / name)
            self.assertEqual(result.returncode, 78, name)
            self.assertEqual(len(result.stderr.splitlines()), 2, result.stderr)
            self.assertIn(f"  - {name} (", result.stderr)

    def test_absent_library_is_named(self):
        self.furnish()
        self.program("pkg-config", '#!/bin/sh\n[ "$2" != "mpv >= 1.109" ]\n')
        result = self.check()
        self.assertEqual(result.returncode, 78)
        self.assertIn("libmpv-dev", result.stderr)

    def test_another_toolchain_is_refused(self):
        self.furnish("1.96.1")
        result = self.check()
        self.assertEqual(result.returncode, 78)
        self.assertIn("found: cargo 1.96.1", result.stderr)

    def test_list_covers_every_package_of_the_container(self):
        log = self.root / "packages"
        self.program("sudo", f'#!/bin/sh\necho "$@" >>{log}\n')
        subprocess.run([shutil.which("bash"), SCRIPTS / "ci-linux-deps.sh"], check=True,
                       env={"PATH": str(self.bin)})
        installed = log.read_text().splitlines()[-1].split(" -y ")[1].split()
        self.assertGreater(len(installed), 20)
        self.assertEqual(set(installed) - {package for _, package in self.table()}, set())

    def test_runner_needs_the_client(self):
        self.assertIn("build-slot", [probe for probe, _ in self.table("runner")])


class Commands(Bench):
    """ci-rust-check.sh with a stand-in cargo that records its calls."""

    def run_check(self, task, fail="nothing"):
        targets = [{"kind": ["test"], "name": name} for name in ("one", "real_mpv_local_handoff")]
        metadata = json.dumps({"packages": [{"name": "p", "targets": targets}]})
        self.program("cargo", "#!/bin/sh\n"
                     f"if [ \"$1\" = metadata ]; then echo '{metadata}'; exit 0; fi\n"
                     f"echo \"$*\" >>{self.root}/calls\n"
                     f"case \"$*\" in *{fail}*) exit 101;; esac\n")
        result = subprocess.run(["bash", SCRIPTS / "ci-rust-check.sh", task], text=True,
                                capture_output=True,
                                env={**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}"})
        return result.returncode, (self.root / "calls").read_text().splitlines()

    def test_clippy_denies_warnings(self):
        code, calls = self.run_check("clippy")
        self.assertEqual((code, calls), (0, ["clippy --workspace --all-targets -- -D warnings"]))

    def test_tests_leave_out_only_the_playback_binary(self):
        code, calls = self.run_check("tests")
        self.assertEqual((code, calls), (0, ["test --workspace --lib --bins --test=one",
                                             "test --workspace --doc"]))

    def test_failure_is_the_exit_code(self):
        self.assertEqual(self.run_check("tests", fail="--bins")[0], 101)


if __name__ == "__main__":
    unittest.main()
