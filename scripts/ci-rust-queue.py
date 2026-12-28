#!/usr/bin/env python3
"""Run Clippy and the workspace tests of this commit as two parallel build queue tasks.

Exit code:
  3   no machine: a task was without one for NO_MACHINE_SECONDS or never began, and nothing
      has failed. The tasks are withdrawn, and the workflow reports infrastructure failure
  0   both tasks passed: exit 0, a receipt that agrees, their own "finished" line and, for
      the tests, `test result:` lines
  1   Clippy or a test failed, by the task's own word
  75  infrastructure: no free machine, a timeout, a lost connection, no receipt, an
      out-of-memory kill, a machine without the needed programs. Nothing is known about
      the code, so this is never green and never called a test failure

The client writes to files, not to a pipe, so its exit code is its own. Both logs are
printed in full, the failed tests once more at the end. Only the queue's own lines are cut
down to numbers: they can name its machines and other projects, and this log is public.

Cancelling: SIGTERM, SIGINT and SIGHUP are passed on to both clients, which get GRACE
seconds to withdraw their tasks. If this process is killed outright, the kernel sends the
clients SIGTERM. What a client does with it on a remote machine is up to the client; a
task it leaves behind ends at --timeout-minutes.
"""
import ctypes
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
WAIT_MINUTES = 15
# A normal workspace run takes 12-14 minutes; 28 minutes gives a slow machine 2x headroom
# while staying inside DEADLINE_SECONDS so the queue stops a prompt task before we do.
RUN_MINUTES = 28
# Same-repository pull requests on the light runner have a 40-minute job timeout, and the
# job spends a few minutes on checkout, gates, client setup and post-queue steps. Ending at
# 32 minutes lets this client withdraw both tasks and print INFRASTRUCTURE before the
# runner cuts the job off.
DEADLINE_SECONDS = 32 * 60
NO_MACHINE_SECONDS = 5 * 60
# A task can lose its place and wait again. Only fail fast for a retry while enough time
# remains inside DEADLINE_SECONDS for a normal 12-14 minute run to finish.
LAST_CHANCE_SECONDS = 15 * 60
GRACE = 15
INFRASTRUCTURE = 75
NO_MACHINE = 3
# The queue sets this to 1 on a machine it deletes after the task. Only there may a task
# install packages. The name is written here and nowhere else.
DISPOSABLE = "BUILD_SLOT_DISPOSABLE"
SECRET = re.compile(r"TOKEN|SECRET|PASSWORD|CREDENTIAL|_KEY$", re.IGNORECASE)
# The last of these lines says whether a task has a machine now.
PLACE = re.compile(r"^build-slot: (PLACED|SLOT=|QUEUED|REQUEUE|QUEUE_TIMEOUT|INFRA|STOP:)", re.MULTILINE)
# The first words of ci-rust-queue-task.sh on the machine.
BEGUN = "okp-queue-task: "
FAILED_TEST = re.compile(r"^test (.+) \.\.\. FAILED$", re.MULTILINE)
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
    if not isinstance(receipt, dict):
        if FAILED_TEST.search(log):
            return "failed", "a test failed before the task was cut off"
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
    found = FAILED_TEST.findall(log)
    found += [" ".join(match.split()) for match in
              re.findall(r"^error(?:\[\w+\])?: .+(?:\n +--> .+)?", log, re.MULTILINE)]
    return list(dict.fromkeys(found))


def read_receipt(path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def without_machine(clients, directory, since, now):
    """The tasks that ended before they began, whatever the client's exit code, or had no
    machine for too long. Keeps `since` up to date."""
    lost = []
    for task, client in clients.items():
        ended = client.poll() is not None
        log = read_log(directory, task)
        places = PLACE.findall(log)
        if places and places[-1] in ("PLACED", "SLOT="):
            since[task] = now
        elif BEGUN not in log if ended else now - since[task] > NO_MACHINE_SECONDS:
            lost.append(task)
    return lost


def wait(clients, directory):
    """Until every client ended, or the deadline. Says once a minute that it is alive.

    Ends earlier when a task has no machine and the container still has the time; returns
    these tasks.
    """
    started = time.monotonic()
    said = 0
    since = dict.fromkeys(clients, 0)
    while True:
        # Before the look at the logs, so that the last look sees all a client has said.
        working = any(client.poll() is None for client in clients.values())
        passed = time.monotonic() - started
        lost = without_machine(clients, directory, since, passed)
        if lost and passed <= LAST_CHANCE_SECONDS:
            return lost
        if not working:
            return []
        if passed > DEADLINE_SECONDS:
            print("The queue did not answer in time; withdrawing the tasks.", flush=True)
            stop(clients.values())
            return []
        if passed // 60 > said:
            said = passed // 60
            waiting = [task for task, client in clients.items() if client.poll() is None]
            print(f"{int(said)} min: waiting for {', '.join(waiting)}", flush=True)
        time.sleep(0.5)


def read_log(directory, task):
    return ANSI.sub("", (directory / task / "output.log").read_text("utf-8", errors="replace"))


def report(clients, directory):
    outcome, summary = {}, []
    for task, client in clients.items():
        log = read_log(directory, task)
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
    print("\n".join(summary), flush=True)
    if "failed" in outcome.values():
        return 1
    return 0 if set(outcome.values()) == {"passed"} else INFRASTRUCTURE


def main():
    def cancel(number, _frame):
        raise Cancelled(number)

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
            for task in TASKS:
                clients[task] = start(task, sha, directory)
            print(f"{sha}: {' and '.join(TASKS)} are in the build queue.", flush=True)
            lost = wait(clients, directory)
            if lost:
                print(f"No machine for {' and '.join(lost)}; withdrawing the tasks.", flush=True)
                stop(clients.values())
                if not any(classify(task, client.returncode, read_log(directory, task),
                                    read_receipt(directory / task / "receipt.json"))[0] == "failed"
                           for task, client in clients.items()):
                    return NO_MACHINE
        except Cancelled as cancelled:
            for number in signals:
                signal.signal(number, signal.SIG_IGN)
            print("Cancelled: withdrawing both tasks from the queue.", flush=True)
            stop(clients.values())
            return 128 + cancelled.args[0]
        except OSError as error:
            stop(clients.values())
            print(f"INFRASTRUCTURE, not a test failure: the queue client did not start: {error}")
            return INFRASTRUCTURE
        return report(clients, directory)


if __name__ == "__main__":
    sys.exit(main())
