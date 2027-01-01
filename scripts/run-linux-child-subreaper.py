#!/usr/bin/env python3
"""Run a command as a Linux child subreaper and drain its process tree."""

from __future__ import annotations

import ctypes
import os
import signal
import subprocess
import sys
import time
from pathlib import Path


PR_SET_CHILD_SUBREAPER = 36
TERM_GRACE_SECONDS = 2.0
KILL_GRACE_SECONDS = 2.0
UNINTERRUPTIBLE_KILL_GRACE_SECONDS = 30.0


def enable_child_subreaper() -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def process_parents() -> dict[int, int]:
    parents: dict[int, int] = {}
    for stat_path in Path("/proc").glob("[0-9]*/stat"):
        try:
            stat = stat_path.read_text()
            fields = stat.rsplit(") ", 1)[1].split()
            parents[int(stat_path.parent.name)] = int(fields[1])
        except (IndexError, OSError, ValueError):
            continue
    return parents


def descendant_pids(root_pid: int) -> list[int]:
    parents = process_parents()
    descendants: set[int] = set()
    frontier = [root_pid]
    while frontier:
        parent = frontier.pop()
        children = [pid for pid, ppid in parents.items() if ppid == parent]
        for child in children:
            if child not in descendants:
                descendants.add(child)
                frontier.append(child)
    return sorted(descendants, reverse=True)


def reap_exited_children() -> None:
    while True:
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return
        if pid == 0:
            return


def signal_descendants(root_pid: int, sig: signal.Signals) -> None:
    for pid in descendant_pids(root_pid):
        try:
            os.kill(pid, sig)
        except ProcessLookupError:
            continue


def describe(pid: int) -> str:
    """Name of a process, and state and place in the kernel of its first threads.

    A process that outlives SIGKILL waits in the kernel or is a zombie nobody collects, and its
    number alone tells nothing once it is gone.
    """

    def read(path: Path) -> str:
        try:
            return path.read_bytes().replace(b"\0", b" ").decode(errors="replace").strip()
        except OSError:
            return "?"

    process = Path(f"/proc/{pid}")
    threads = []
    for thread in sorted(process.glob("task/*")):
        state = read(thread / "stat").rsplit(") ", 1)[-1][:1]
        threads.append(f"{read(thread / 'comm')}={state}:{read(thread / 'wchan')}")
    return f"{pid} [{read(process / 'cmdline')[:120] or read(process / 'comm')}] {' '.join(threads[:6])}"


def has_uninterruptible_thread(pid: int) -> bool:
    # A sleeping group leader can have a worker still blocked in the kernel.
    for thread in Path(f"/proc/{pid}").glob("task/[0-9]*"):
        try:
            stat = (thread / "stat").read_text(errors="replace")
            if stat.rsplit(") ", 1)[-1].startswith("D "):
                return True
        except OSError:
            continue
    return False


def drain_descendants(root_pid: int, sig: signal.Signals, timeout: float) -> bool:
    started = time.monotonic()
    while True:
        signal_descendants(root_pid, sig)
        reap_exited_children()
        remaining = descendant_pids(root_pid)
        if not remaining:
            return True
        elapsed = time.monotonic() - started
        if elapsed >= timeout:
            # SIGKILL is pending while a thread blocks in the kernel (e.g. disk I/O).
            # Extend only while every remaining process is held up this way.
            if sig != signal.SIGKILL or elapsed >= UNINTERRUPTIBLE_KILL_GRACE_SECONDS:
                return False
            unblocked = {pid for pid in remaining if not has_uninterruptible_thread(pid)}
            if unblocked:
                # A thread can disappear (or become a zombie) between the two /proc reads.
                reap_exited_children()
                if unblocked.intersection(descendant_pids(root_pid)):
                    return False
        time.sleep(0.02)


def normalized_status(returncode: int) -> int:
    if returncode >= 0:
        return returncode
    return 128 - returncode


def main() -> int:
    if len(sys.argv) < 2:
        print("usage: run-linux-child-subreaper.py <command> [args...]", file=sys.stderr)
        return 2

    try:
        enable_child_subreaper()
    except OSError as error:
        print(f"Failed to enable Linux child subreaper: {error}", file=sys.stderr)
        return 125

    command = subprocess.Popen(sys.argv[1:])
    command_status = normalized_status(command.wait())
    root_pid = os.getpid()

    if not drain_descendants(root_pid, signal.SIGTERM, TERM_GRACE_SECONDS):
        if not drain_descendants(root_pid, signal.SIGKILL, KILL_GRACE_SECONDS):
            remaining = descendant_pids(root_pid)
            print(
                "Failed to reap isolated session descendants: "
                + "; ".join(describe(pid) for pid in remaining),
                file=sys.stderr,
            )
            return 125

    reap_exited_children()
    return command_status


if __name__ == "__main__":
    sys.exit(main())
