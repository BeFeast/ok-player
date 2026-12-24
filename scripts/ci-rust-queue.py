#!/usr/bin/env python3
"""Run the checks of this commit as parallel build queue tasks.

  ci-rust-queue.py           Clippy and the workspace tests, for "Rust workspace (Linux)"
  ci-rust-queue.py smokes    the parts of scripts/ci-smokes.py, for "Linux smokes"

Exit code:
  0   every task passed: exit 0, a receipt that agrees, its own "finished" line and, for
      the tests, `test result:` lines. For the smokes also: every check of the workflow
      passed in one of the parts
  1   Clippy, a test or a smoke failed, by the task's own word
  75  infrastructure: no free machine, a timeout, a lost connection, no receipt, an
      out-of-memory kill, a machine without the needed programs. Nothing is known about
      the code, so this is never green and never called a test failure

The smokes write `done=true` to $GITHUB_OUTPUT when this is their answer. When a part has no
machine after SMOKES_WAIT_SECONDS, and no check has failed in another one, the parts are
withdrawn and the exit code is 0 without that line: the job runs the checks in its container.

The client writes to files, not to a pipe, so its exit code is its own. All logs are
printed in full, the failed tests once more at the end. Only the queue's own lines are cut
down to numbers: they can name its machines and other projects, and this log is public.

Cancelling: SIGTERM, SIGINT and SIGHUP are passed on to all clients, which get GRACE
seconds to withdraw their tasks. If this process is killed outright, the kernel sends the
clients SIGTERM. What a client does with it on a remote machine is up to the client; a
task it leaves behind ends at --timeout-minutes.
"""
import ctypes
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time

TASKS = ("clippy", "tests")
# Three machines take about 10 minutes, five would save less than one.
SMOKES = tuple(f"smokes-{part}-of-3" for part in range(1, 4))
SMOKES_WAIT_SECONDS = 300
WAIT_MINUTES = 20
# A slow machine needed more than 30 minutes for tests that take 10 elsewhere.
RUN_MINUTES = 50
# Less than both together: some runners stop a job at 60 minutes, whatever it allows itself,
# and the job needs a minute before and after this. Then the answer is ours, with its reason.
DEADLINE_SECONDS = 55 * 60
GRACE = 15
INFRASTRUCTURE = 75
# The queue sets this to 1 on a machine it deletes after the task. Only there may a task
# install packages. The name is written here and nowhere else.
DISPOSABLE = "BUILD_SLOT_DISPOSABLE"
SECRET = re.compile(r"TOKEN|SECRET|PASSWORD|CREDENTIAL|_KEY$", re.IGNORECASE)
PLACED = re.compile(r"^build-slot: (?:PLACED\b|SLOT=)", re.MULTILINE)
SMOKE_FAILED = re.compile(r"^okp-smoke: failed\t\d+\t(.+)$", re.MULTILINE)
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
REASONS = {
    69: "installing packages or the toolchain on the disposable machine failed",
    75: "the queue had no free machine or gave no answer",
    78: "the machine lacks programs or libraries, see the list in the log",
    124: "the queue stopped the task at its time limit",
    137: "the task was killed",
    143: "the task was stopped",
    255: "the connection to the machine was lost",
}
# What may be shown of a line the queue's client wrote itself, and of a receipt.
QUEUE_LINE = re.compile(r"^build-slot: .*$", re.MULTILINE)
QUEUE_WORDS = re.compile(r"\b(?:QUEUED|PLACED|DONE|STOP)\b|\b(?:rc|exit|slot|waited|ran|queue|memory_peak|oom_kill)=[\w.]+")
SSH_LINE = re.compile(r"^(?:ssh|kex_exchange_identification|Connection (?:to|closed|reset)|client_loop)\b.*$",
                      re.MULTILINE)
RECEIPT_WORDS = ("exit", "waited_s", "ran_s", "oom_kill")
LIBC = ctypes.CDLL(None, use_errno=True)


class Cancelled(Exception):
    pass


def load_smokes():
    """scripts/ci-smokes.py, which knows the checks of the smokes."""
    path = Path(__file__).resolve().with_name("ci-smokes.py")
    spec = importlib.util.spec_from_file_location("ci_smokes", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def client_environment():
    """Without the job's secrets, which the client would show in a process list, and
    without what only the queue may decide: its machine's settings and whether that
    machine is disposable. By itself the client prints only the end of a long log."""
    kept = {name: value for name, value in os.environ.items()
            if not SECRET.search(name) and name not in ("CARGO_BUILD_JOBS", "RUSTUP_TOOLCHAIN", DISPOSABLE)}
    return {**kept, "BUILD_SLOT_RAW_OUTPUT": "1"}


def public(log):
    """The log without what the queue says about its machines and other work."""
    log = QUEUE_LINE.sub(lambda line: " ".join(["build-slot:", *QUEUE_WORDS.findall(line[0])]), log)
    return SSH_LINE.sub("ssh: the connection to the queue ended", log)


def start(task, sha, directory):
    label = f"ci-{os.environ.get('GITHUB_RUN_ID', 'manual')}-{task}"
    # The client keeps a log of its own next to the receipt, under the same name each time.
    (directory / task).mkdir()
    # No permanent machine of the queue has the whole list of programs, and nothing may be
    # installed there.
    command = ["build-slot", "run", "--project", "ok-player", "--label", label,
               "--needs", "disposable",
               "--source-git", ".", "--source-rev", sha,
               "--wait-minutes", str(WAIT_MINUTES), "--timeout-minutes", str(RUN_MINUTES),
               "--receipt", str(directory / task / "receipt.json"),
               "--", "bash", "scripts/ci-rust-queue-task.sh", task, DISPOSABLE]
    with open(directory / task / "output.log", "wb") as log:
        # Its own session, so that a runner killing this process group does not take the
        # client before it can withdraw the task.
        return subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log,
                                stderr=subprocess.STDOUT, env=client_environment(),
                                start_new_session=True,
                                preexec_fn=lambda: LIBC.prctl(1, int(signal.SIGTERM), 0, 0, 0))


def stop(clients):
    def send(number):
        for client in clients:
            if client.poll() is None:
                os.killpg(client.pid, number)

    send(signal.SIGTERM)
    limit = time.monotonic() + GRACE
    while any(client.poll() is None for client in clients) and time.monotonic() < limit:
        time.sleep(0.1)
    send(signal.SIGKILL)


def classify(task, code, log, receipt):
    """("passed" | "failed" | "infrastructure", reason) of one finished client."""
    finished = re.findall(rf"^okp-queue-task: {task} finished exit=(\d+)$", log, re.MULTILINE)
    results = re.findall(r"^test result: (\w+)\. (\d+) passed", log, re.MULTILINE)
    if SMOKE_FAILED.search(log):
        # Known as soon as the check ended, whatever became of the machine after it.
        return "failed", "a check failed"
    if not isinstance(receipt, dict):
        return "infrastructure", REASONS.get(code, "the queue left no readable receipt")
    if type(receipt.get("exit")) is not int or receipt["exit"] != code:
        return "infrastructure", (f"the receipt says exit {receipt.get('exit')}, "
                                  f"the client {code}")
    # Not every machine counts these. Without the field the task's own last line decides: a
    # task that was killed never wrote it.
    out_of_memory = receipt.get("oom_kill", 0)
    if type(out_of_memory) is not int or out_of_memory < 0:
        return "infrastructure", f"the receipt says oom_kill {out_of_memory!r}"
    if out_of_memory:
        return "infrastructure", "the machine ran out of memory"
    if finished != [str(code)]:
        return "infrastructure", REASONS.get(code, "the task did not run to its end")
    if code:
        return "failed", f"exit {code}"
    if task == "tests":
        if any(word != "ok" for word, _ in results):
            return "failed", "a failed test result in a task that ended with exit 0"
        if not sum(int(passed) for _, passed in results):
            return "infrastructure", "exit 0 without any passed test in the log"
    return "passed", "exit 0"


def failures(log):
    """The failed tests and the compiler errors of a log, each once, in order."""
    found = re.findall(r"^test (.+) \.\.\. FAILED$", log, re.MULTILINE)
    found += SMOKE_FAILED.findall(log)
    found += [" ".join(match.split()) for match in
              re.findall(r"^error(?:\[\w+\])?: .+(?:\n +--> .+)?", log, re.MULTILINE)]
    return list(dict.fromkeys(found))


def lost_smokes(logs):
    """The checks of the workflow that no part reports as passed.

    A part that skipped a check, or a machine that planned other parts than this checkout
    does, must not end green because nothing in it failed.
    """
    smokes = load_smokes()
    passed = {name for log in logs for result, _, name in smokes.LINE.findall(log) if result == "passed"}
    return [check["name"] for check in smokes.checks() if check["name"] not in passed]


def read_log(directory, task):
    return ANSI.sub("", (directory / task / "output.log").read_text("utf-8", errors="replace"))


def read_receipt(path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def without_machine(clients, directory, waited):
    """The parts of the smokes that ended without a machine or waited too long for one."""
    return [task for task, client in clients.items()
            if (client.poll() is not None or waited > SMOKES_WAIT_SECONDS)
            and not PLACED.search(read_log(directory, task))]


def wait(clients, directory=None):
    """Until every client ended, or the deadline. Says once a minute that it is alive.

    With a directory, of the smokes, also until one of them has no machine; returns these.
    """
    started = time.monotonic()
    said = 0
    while any(client.poll() is None for client in clients.values()):
        passed = time.monotonic() - started
        if passed > DEADLINE_SECONDS:
            print("The queue did not answer in time; withdrawing the tasks.", flush=True)
            stop(clients.values())
            return []
        if passed // 60 > said:
            said = passed // 60
            waiting = [task for task, client in clients.items() if client.poll() is None]
            print(f"{int(said)} min: waiting for {', '.join(waiting)}", flush=True)
        if directory and (lost := without_machine(clients, directory, passed)):
            return lost
        time.sleep(0.2)
    return without_machine(clients, directory, 0) if directory else []


def report(clients, directory):
    outcome, summary, logs = {}, [], []
    for task, client in clients.items():
        log = read_log(directory, task)
        logs.append(log)
        receipt = read_receipt(directory / task / "receipt.json")
        outcome[task], reason = classify(task, client.returncode, log, receipt)
        numbers = {word: receipt[word] for word in RECEIPT_WORDS if word in receipt} \
            if isinstance(receipt, dict) else None
        print(f"::group::{task}: full log\n{public(log).rstrip()}\nreceipt: {json.dumps(numbers)}\n"
              "::endgroup::")
        if outcome[task] == "passed":
            summary.append(f"{task}: passed")
        elif outcome[task] == "failed":
            summary.append(f"{task}: FAILED ({reason})")
            summary += [f"  {line}" for line in failures(log)]
        else:
            summary.append(f"{task}: INFRASTRUCTURE, not a test failure: {reason}. "
                           "Nothing is known about the code; run the job again.")
            missing = re.search(r"^This machine cannot run the check\. Missing:\n(?:  - .+\n?)+",
                                log, re.MULTILINE)
            summary += missing[0].rstrip().splitlines() if missing else []
    if set(outcome) == set(SMOKES) and set(outcome.values()) == {"passed"} and (lost := lost_smokes(logs)):
        outcome["the list of checks"] = "infrastructure"
        summary += ["INFRASTRUCTURE, not a test failure: no part reports these checks:",
                    *(f"  {name}" for name in lost)]
    print("\n".join(summary), flush=True)
    if "failed" in outcome.values():
        return 1
    return 0 if set(outcome.values()) == {"passed"} else INFRASTRUCTURE


def main():
    def cancel(number, _frame):
        raise Cancelled(number)

    smokes = sys.argv[1:] == ["smokes"]
    tasks = SMOKES if smokes else TASKS
    os.chdir(Path(__file__).resolve().parents[1])
    sha = subprocess.run(["git", "rev-parse", "HEAD"], check=True, text=True,
                         stdout=subprocess.PIPE).stdout.strip()
    signals = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)
    for number in signals:
        signal.signal(number, cancel)
    clients = {}
    with tempfile.TemporaryDirectory(prefix="rust-queue-") as name:
        directory = Path(name)
        try:
            for task in tasks:
                clients[task] = start(task, sha, directory)
            print(f"{sha}: {' and '.join(tasks)} are in the build queue.", flush=True)
            lost = wait(clients, directory if smokes else None)
            if lost:
                print(f"No machine for {', '.join(lost)}; withdrawing the parts.", flush=True)
                stop(clients.values())
                if not any(SMOKE_FAILED.search(read_log(directory, task)) for task in tasks):
                    print("The checks run in this container.", flush=True)
                    return 0
        except Cancelled as cancelled:
            for number in signals:
                signal.signal(number, signal.SIG_IGN)
            print("Cancelled: withdrawing the tasks from the queue.", flush=True)
            stop(clients.values())
            return 128 + cancelled.args[0]
        except OSError as error:
            stop(clients.values())
            print(f"INFRASTRUCTURE, not a test failure: the queue client did not start: {error}")
            return INFRASTRUCTURE
        if smokes:
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
                output.write("done=true\n")
        return report(clients, directory)


if __name__ == "__main__":
    sys.exit(main())
