#!/usr/bin/env python3
"""The build queue path of the required Linux check, run against a stand-in client.

Nothing here compiles Rust: build-slot, cargo and the system tools are small scripts.
"""
from concurrent.futures import ThreadPoolExecutor
import ctypes
import fcntl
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
task = sys.argv[sys.argv.index("scripts/ci-rust-queue-task.sh") + 1]
plan = json.loads((fake / "plan.json").read_text())[task]
(fake / (task + ".call")).write_text(json.dumps([sys.argv[1:], dict(os.environ)]))
part = fake / (task + ".part")
part.write_text(str(os.getpid()))
part.rename(fake / (task + ".pid"))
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
if plan.get("after"):
    # Until ci-rust-queue.py has seen the other client end: up to then its process id is taken.
    limit = time.time() + 20
    other = fake / (plan["after"] + ".pid")
    while not other.exists() or pathlib.Path("/proc", other.read_text()).exists():
        if time.time() > limit:
            sys.exit(98)
        time.sleep(0.02)
if plan.get("hang"):
    (fake / (task + ".hanging")).write_text("")
    time.sleep(60)
print(plan.get("log", ""), flush=True)
time.sleep(plan.get("pause", 0))
for pause, words in plan.get("later", []):
    print(words, flush=True)
    time.sleep(pause)
if plan.get("stuck"):
    time.sleep(60)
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
                 rust_queue.DISPOSABLE: "1",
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
        # A task that has not failed yet when the other one is lost counts as not known (#1772).
        code, output = self.play(clippy={"exit": 75, "after": "tests"},
                                 tests={**played("tests", 101), "pause": 1})
        self.assertEqual(code, 1, output)

    def verdict(self, plan):
        """The decision about one task alone, without starting a client."""
        try:
            receipt = json.loads(plan.get("receipt") or "")
        except ValueError:
            receipt = None
        return rust_queue.classify("tests", plan["exit"], plan.get("log", ""), receipt)

    def test_no_free_machine_is_infrastructure(self):
        self.assertEqual(self.verdict({"exit": 75})[0], "infrastructure")

    PLACED = "build-slot: PLACED host=gamma slot=6 waited=1s\n"
    QUEUED = "build-slot: QUEUED queue=4 waited=0s\n"

    def placed(self, plan):
        return {**plan, "log": self.PLACED + plan["log"]}

    def without_machine(self, seconds=3, last_chance=60, deadline=20, **plans):
        """The exit code and the words of a run whose waits are cut to seconds. They leave a
        client of a busy computer the time to say that it has a machine."""
        self.program("build-slot", CLIENT)
        good = {"clippy": self.placed(GOOD_CLIPPY), "tests": self.placed(GOOD_TESTS)}
        (self.root / "plan.json").write_text(json.dumps({**good, **plans}))
        starter = self.root / "start.py"
        starter.write_text(
            "import importlib.util, sys\n"
            f"spec = importlib.util.spec_from_file_location('q', {str(SCRIPTS / 'ci-rust-queue.py')!r})\n"
            "queue = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(queue)\n"
            f"queue.NO_MACHINE_SECONDS = {seconds}\nqueue.LAST_CHANCE_SECONDS = {last_chance}\n"
            f"queue.DEADLINE_SECONDS = {deadline}\nsys.exit(queue.main())\n")
        result = subprocess.run(
            [sys.executable, "-B", starter], text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            timeout=60, env={**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE": str(self.root)})
        return result.returncode, result.stdout

    def withdrawn(self):
        return sorted(path.stem for path in self.root.glob("*.withdrawn"))

    def test_a_task_that_waits_too_long_for_a_machine_leaves_the_work_to_the_container(self):
        code, output = self.without_machine(tests={"stuck": True, "log": self.QUEUED})
        self.assertEqual((code, self.withdrawn()), (rust_queue.NO_MACHINE, ["tests"]), output)

    def test_a_refused_task_leaves_the_work_to_the_container_and_the_other_one_is_withdrawn(self):
        # No free machine, a wrong call, a wrong host, a broken client, a lost connection.
        for refusal in (75, 64, 76, 1, 255):
            with self.subTest(exit=refusal):
                (self.root / "clippy.withdrawn").unlink(missing_ok=True)
                code, output = self.without_machine(
                    seconds=60, tests={"exit": refusal, "log": "build-slot: STOP: not here", "pause": 1},
                    clippy={"stuck": True, "log": self.PLACED})
                self.assertEqual((code, self.withdrawn()), (rust_queue.NO_MACHINE, ["clippy"]), output)

    def test_a_task_that_ended_after_it_had_a_machine_is_not_sent_to_the_container(self):
        code, output = self.without_machine(tests={"exit": 76, "log": self.PLACED})
        self.assertEqual(code, 75, output)

    def test_a_task_that_lost_its_place_and_waits_again_is_without_a_machine(self):
        again = self.PLACED + "build-slot: REQUEUE: the machine is needed; back to the queue\n"
        code, output = self.without_machine(tests={"stuck": True, "log": again})
        self.assertEqual(code, rust_queue.NO_MACHINE, output)

    def test_a_task_that_works_longer_than_the_wait_is_left_alone(self):
        slow = {**self.placed(GOOD_TESTS), "pause": 5}
        code, output = self.without_machine(tests=slow)
        self.assertEqual((code, self.withdrawn()), (0, []), output)

    def test_a_task_that_lost_its_place_has_the_whole_wait_again(self):
        requeued = "build-slot: REQUEUE: the machine is needed; back to the queue"
        moved = {**GOOD_TESTS, "log": self.PLACED, "pause": 5,
                 "later": [[1, requeued], [0, self.PLACED + GOOD_TESTS["log"]]]}
        code, output = self.without_machine(tests=moved)
        self.assertEqual((code, self.withdrawn()), (0, []), output)

    def test_a_missing_machine_does_not_hide_a_failure(self):
        bad = self.PLACED + "test a::bad ... FAILED\n"
        for tests in ({"stuck": True, "log": bad}, played("tests", 101, bad)):
            code, output = self.without_machine(
                tests=tests, clippy={"stuck": True, "log": self.QUEUED})
            self.assertEqual(code, 1, output)
            self.assertIn("a::bad", output.rsplit("::endgroup::", 1)[1])

    def test_too_late_for_the_container_is_red_infrastructure(self):
        code, output = self.without_machine(seconds=1, last_chance=0, deadline=3, tests={"stuck": True, "log": self.QUEUED})
        self.assertEqual(code, 75, output)

    def test_the_last_chance_retry_fits_inside_the_client_deadline(self):
        self.assertEqual(rust_queue.NO_MACHINE_SECONDS, 300)
        # A normal run takes 12-14 minutes; only fail fast for a retry while one still fits.
        self.assertLessEqual(rust_queue.LAST_CHANCE_SECONDS + 14 * 60, rust_queue.DEADLINE_SECONDS)

    def test_deadline_withdraws_running_tasks_and_exits_infrastructure(self):
        code, output = self.without_machine(
            seconds=60, last_chance=60, deadline=2,
            clippy={"stuck": True, "log": self.PLACED},
            tests={"stuck": True, "log": self.PLACED})
        self.assertEqual((code, self.withdrawn()), (rust_queue.INFRASTRUCTURE, ["clippy", "tests"]), output)
        self.assertIn("withdrawing the tasks", output)
        self.assertIn("INFRASTRUCTURE, not a test failure", output)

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
        for receipt in ("", "[]", '{"exit": 1, "oom_kill": 0}', '{"oom_kill": 0}'):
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

    def short(self, plan):
        """The plan with the receipt of a machine that does not count out-of-memory kills."""
        receipt = {"exit": plan["exit"], "deleted": True, "host": "vm", "ran_s": 9}
        return {**plan, "receipt": json.dumps(receipt)}

    def test_receipt_without_a_memory_count_leaves_the_verdict_to_the_task(self):
        code, output = self.play(clippy=self.short(GOOD_CLIPPY), tests=self.short(GOOD_TESTS))
        self.assertEqual(code, 0, output)
        self.assertEqual(self.verdict(self.short(played("tests", 101)))[0], "failed")

    def test_killed_task_without_a_memory_count_is_not_green_and_not_a_test_failure(self):
        for code in (0, 101, 137):
            killed = self.short({"exit": code, "log": "okp-queue-task: tests started\n"
                                 "test result: ok. 3 passed; 0 failed"})
            self.assertEqual(self.verdict(killed)[0], "infrastructure", code)

    def test_strange_memory_count_is_refused(self):
        for value in (None, "0", True, -1, 0.0):
            state, reason = self.verdict(
                {**GOOD_TESTS, "receipt": json.dumps({"exit": 0, "oom_kill": value})})
            self.assertEqual(state, "infrastructure", value)
            self.assertIn("oom_kill", reason)

    def test_the_reason_names_the_cause_and_not_the_memory(self):
        for code, words in ((78, "lacks programs"), (69, "installing"), (124, "time limit")):
            reason = self.verdict(self.short({"exit": code}))[1]
            self.assertIn(words, reason)
            self.assertNotIn("memory", reason)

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
        labels, folders = set(), set()
        for task in ("clippy", "tests"):
            arguments, environment = json.loads((self.root / f"{task}.call").read_text())
            options = dict(zip(arguments[1:], arguments[2:]))
            self.assertEqual(arguments[0], "run")
            self.assertEqual(options["--project"], "ok-player")
            self.assertEqual(options["--needs"], "disposable")
            self.assertEqual(options["--source-rev"], HEAD)
            self.assertEqual(arguments[arguments.index("--"):],
                             ["--", "bash", "scripts/ci-rust-queue-task.sh", task,
                              rust_queue.DISPOSABLE])
            # Only the queue may say that, not the environment of the job.
            self.assertNotIn(rust_queue.DISPOSABLE, environment)
            self.assertNotIn("hidden", environment.values())
            self.assertNotIn("CARGO_BUILD_JOBS", environment)
            # The client prints only the end of a long log without it.
            self.assertEqual(environment["BUILD_SLOT_RAW_OUTPUT"], "1")
            labels.add(options["--label"])
            folders.add(Path(options["--receipt"]).parent)
        self.assertEqual(labels, {"ci-42-clippy", "ci-42-tests"})
        self.assertEqual(len(folders), 2, "the client writes its own log next to the receipt")

    def test_a_slow_machine_gets_its_time_and_the_answer_comes_before_the_runner_stops_the_job(self):
        code, output = self.play()
        self.assertEqual(code, 0, output)
        for task in ("clippy", "tests"):
            arguments, _ = json.loads((self.root / f"{task}.call").read_text())
            minutes = int(arguments[arguments.index("--timeout-minutes") + 1])
            # Normal runs take 12-14 minutes; give slow machines at least 2x headroom inside DEADLINE_SECONDS.
            self.assertGreaterEqual(minutes, 25)
            # A task that got its machine at once is stopped by the queue, not by us.
            self.assertGreater(rust_queue.DEADLINE_SECONDS, minutes * 60 + 120)
        # Light-runner PR jobs time out at 40 minutes; leave at least 5 minutes for pre/post steps and grace.
        self.assertLessEqual(rust_queue.DEADLINE_SECONDS + rust_queue.GRACE + 5 * 60, 40 * 60)

    def test_the_public_log_names_no_machine_and_no_other_project(self):
        said = ('build-slot: QUEUED project=ok-player label=ci-42-tests busy=3/15 queue=4 waited=15s '
                'reason="alpha: reserved; beta: held for pinned other-project-job"\n'
                "build-slot: PLACED host=gamma slot=6 waited=53s\n"
                "ssh: connect to host queue.internal port 22: Connection refused\n"
                "Connection to queue.internal closed by remote host.")
        tests = played("tests", log="test a::b ... ok\ntest result: ok. 3 passed; 0 failed",
                       host="gamma", ticket="t-1", ran_s=9)
        code, output = self.play(tests={**tests, "log": f"{said}\n{tests['log']}"})
        self.assertEqual(code, 0, output)
        for name in ("alpha", "beta", "gamma", "other-project", "queue.internal", "t-1"):
            self.assertNotIn(name, output)
        self.assertIn("build-slot: QUEUED queue=4 waited=15s\n", output)
        self.assertIn("build-slot: PLACED slot=6 waited=53s\n", output)
        self.assertIn('receipt: {"exit": 0, "ran_s": 9, "oom_kill": 0}', output)
        self.assertIn("test a::b ... ok", output)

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


class Background(Bench):
    """ci-rust-queue-background.sh around a stand-in for ci-rust-queue.py."""

    def setUp(self):
        super().setUp()
        self.scripts = self.root / "scripts"
        self.scripts.mkdir()
        shutil.copy(SCRIPTS / "ci-rust-queue-background.sh", self.scripts)

    def call(self, mode, body=None):
        if body is not None:
            (self.scripts / "ci-rust-queue.py").write_text(body)
        started = time.monotonic()
        result = subprocess.run(
            ["bash", self.scripts / "ci-rust-queue-background.sh", mode, self.root / "queue"],
            text=True, capture_output=True, timeout=30,
            env={**os.environ, "GITHUB_OUTPUT": str(self.root / "github-output")})
        return result.returncode, result.stdout + result.stderr, time.monotonic() - started

    def adopt_orphans(self):
        """As the first process of the job's container: orphans come here, and nobody collects them."""
        prctl, subreaper = ctypes.CDLL(None, use_errno=True).prctl, 36
        self.assertEqual(prctl(subreaper, 1, 0, 0, 0), 0)
        self.addCleanup(prctl, subreaper, 0, 0, 0, 0)

    def collect(self, group):
        try:
            while True:
                os.waitpid(-group, 0)
        except ChildProcessError:
            pass

    def test_start_returns_at_once_and_wait_gives_the_words_and_the_exit_code(self):
        for code in (0, 1, 75):
            shutil.rmtree(self.root / "queue", ignore_errors=True)
            started, _, seconds = self.call(
                "start", f"import sys, time\ntime.sleep(3)\nprint('verdict {code}')\nsys.exit({code})")
            self.assertEqual(started, 0)
            self.assertLess(seconds, 2.5)
            waited, output, _ = self.call("wait")
            self.assertEqual(waited, code)
            self.assertIn(f"verdict {code}", output)

    def test_the_queue_answers_unless_it_had_no_machine(self):
        for code, waited, said in ((0, 0, "done=true\n"), (1, 1, "done=true\n"), (75, 75, "done=true\n"),
                                   (rust_queue.NO_MACHINE, 75, "")):
            shutil.rmtree(self.root / "queue", ignore_errors=True)
            answer = self.root / "github-output"
            answer.write_text("")
            self.call("start", f"import sys\nsys.exit({code})")
            status, output, _ = self.call("wait")
            self.assertEqual((status, answer.read_text()), (waited, said))
            if code == rust_queue.NO_MACHINE:
                self.assertIn("INFRASTRUCTURE, not a test failure", output)

    def test_wait_is_never_green_without_an_answer(self):
        code, output, _ = self.call("wait")
        self.assertEqual(code, 75)
        self.assertIn("INFRASTRUCTURE, not a test failure", output)
        self.adopt_orphans()
        self.call("start", "import time\nprint('begun', flush=True)\ntime.sleep(60)")
        time.sleep(0.5)
        pid = int((self.root / "queue/pid").read_text())
        self.addCleanup(self.collect, pid)
        os.killpg(pid, signal.SIGKILL)
        code, output, _ = self.call("wait")
        self.assertIn("State:\tZ", Path(f"/proc/{pid}/status").read_text(), "as in the container of the job")
        self.assertEqual(code, 75)
        self.assertIn("INFRASTRUCTURE, not a test failure", output)
        self.assertIn("begun", output)


class Task(Bench):
    """ci-rust-queue-task.sh around stand-ins for the two scripts it calls."""

    def run_task(self, requirements, check, disposable=None, **programs):
        """disposable: the value of the queue's mark. Programs log to $HOME/installed."""
        scripts = self.root / "scripts"
        scripts.mkdir()
        log = 'echo "$(basename "$0") $*" >>"$HOME/installed"\n'
        for name in ("sudo", "rustup"):
            self.program(name, f"#!/bin/sh\n{log}{programs.get(name, '')}\n")
        self.program("ci-linux-deps.sh", f"#!/bin/sh\n{log}{programs.get('deps', '')}\n", scripts)
        mark = {} if disposable is None else {rust_queue.DISPOSABLE: disposable}
        shutil.copy(SCRIPTS / "ci-rust-queue-task.sh", scripts)
        self.program("ci-rust-requirements.sh", f"#!/bin/sh\n{requirements}\n", scripts)
        self.program("ci-rust-check.sh", f"#!/bin/sh\n{check}\n", scripts)
        return subprocess.run(
            ["bash", scripts / "ci-rust-queue-task.sh", "tests", rust_queue.DISPOSABLE],
            text=True, capture_output=True,
            env={**os.environ, "RUSTUP_TOOLCHAIN": "1.96.1", "DISPLAY": ":0", **mark,
                 "HOME": str(self.root), "PATH": f"{self.bin}:{os.environ['PATH']}"})

    def installed(self):
        path = self.root / "installed"
        return path.read_text().splitlines() if path.exists() else []

    # Stands in for the list: two packages, and nothing missing.
    LIST = 'if [ "$1" = packages ]; then printf "jq\\ngnupg\\n"; else echo checked "$1"; fi'

    def test_disposable_machine_gets_everything_and_is_checked_all_the_same(self):
        result = self.run_task(self.LIST, "echo compiled", disposable="1")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.installed(), [
            "ci-linux-deps.sh ", "sudo apt-get install -y --no-upgrade jq gnupg",
            "rustup toolchain install 1.98.1 --profile minimal -c clippy --no-self-update"])
        self.assertIn("checked workspace\n", result.stdout)

    def test_still_incomplete_disposable_machine_stops_before_cargo(self):
        result = self.run_task('[ "$1" = packages ] || exit 78', "echo compiled", disposable="1")
        self.assertEqual(result.returncode, 78)
        self.assertTrue(self.installed())
        self.assertNotIn("compiled", result.stdout)

    def test_machine_without_the_exact_mark_is_left_alone(self):
        for mark in (None, "", "0", "true"):
            shutil.rmtree(self.root / "scripts", ignore_errors=True)
            self.assertEqual(self.run_task(self.LIST, "true", disposable=mark).returncode, 0)
            self.assertEqual(self.installed(), [], mark)

    def test_failed_installation_is_neither_a_start_nor_a_test_failure(self):
        for program in ("deps", "sudo", "rustup"):
            shutil.rmtree(self.root / "scripts", ignore_errors=True)
            result = self.run_task(self.LIST, "echo compiled", disposable="1",
                                   **{program: "exit 101"})
            self.assertEqual(result.returncode, 69, program)
            self.assertNotIn("compiled", result.stdout)
            self.assertNotIn("finished", result.stdout)

    def test_two_tasks_on_one_machine_install_one_after_the_other(self):
        lock = open(self.root / ".okp-queue-install.lock", "w")
        self.addCleanup(lock.close)
        fcntl.flock(lock, fcntl.LOCK_EX)
        with ThreadPoolExecutor(1) as other:
            waiting = other.submit(self.run_task, self.LIST, "true", "1")
            time.sleep(0.5)
            before = self.installed()
            fcntl.flock(lock, fcntl.LOCK_UN)
            self.assertEqual(waiting.result(timeout=20).returncode, 0)
        self.assertEqual(before, [])
        self.assertTrue(self.installed())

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

    def test_package_list_is_the_one_that_is_checked(self):
        printed = self.check("packages")
        self.assertEqual(printed.returncode, 0)
        checked = {package for probe, package in self.table() if "toolchain" not in package}
        self.assertEqual(set(printed.stdout.split()), checked)

    def test_runner_needs_the_client(self):
        self.assertIn("build-slot", [probe for probe, _ in self.table("runner")])


class Commands(Bench):
    """ci-rust-check.sh with a stand-in cargo that records its calls."""

    def run_check(self, task, fail="nothing"):
        targets = [{"kind": ["test"], "name": name}
                   for name in ("one", "real_mpv_local_handoff", "real_mpv_web", "real_mpv_web_two")]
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
        self.assertEqual((code, calls), (0, ["clippy --workspace --all-targets -- -D warnings",
                                             "check --locked -p okp-ffi"]))

    def test_tests_leave_out_only_the_playback_binaries(self):
        code, calls = self.run_check("tests")
        self.assertEqual((code, calls), (0, ["test --workspace --lib --bins --test=one"
                                             " --test=real_mpv_web_two",
                                             "test --workspace --doc"]))

    def test_failure_is_the_exit_code(self):
        self.assertEqual(self.run_check("tests", fail="--bins")[0], 101)


if __name__ == "__main__":
    unittest.main()
