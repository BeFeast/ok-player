#!/usr/bin/python3 -I
"""Run tests on a Mac that somebody works on: swift test, xctest, cargo test, the Apple TV tests.

A test that never ended once filled the disk of such a Mac with its memory. macOS only.

    scripts/guarded-test.py [--seconds 300] [--memory-mb 6144] [--start-free 20] [--stop-free 12] [--log FILE] -- COMMAND...

The command gets a session of its own. All of it is ended when it takes too long, when it uses more
memory than allowed, all its programs but the compilers together, with what macOS has compressed
or swapped out, or when the disk runs low. Afterwards nothing of it may be left. It also ends when this
script itself is killed. Exit codes: that of the command, 96 not started, 97 something is left,
99 stopped.
"""
import argparse, ctypes, os, signal, subprocess, sys, time, uuid

POLL = 0.2
# Compilers and linkers. They may need more memory than a test, and do not count.
BUILDS = {'rustc', 'cargo', 'clang', 'clang++', 'cc', 'ld', 'ld64', 'lld', 'swift', 'swiftc', 'swift-frontend', 'swift-build',
          'swift-driver', 'SWBBuildService', 'SWBBuildServiceBundle', 'actool', 'ibtool', 'codesign', 'xcodebuild'}
MARK = 'OKP_GUARDED_TEST'
libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)


def footprint(pid):
    """What Activity Monitor calls Memory: resident, compressed and swapped out."""
    usage = (ctypes.c_uint64 * 64)()  # rusage_info_v0: a uuid of 16 bytes, then counters
    if libproc.proc_pid_rusage(pid, 0, ctypes.byref(usage)) != 0:
        return 0
    return usage[2 + 7]  # ri_phys_footprint


def free_gib():
    disk = os.statvfs('/System/Volumes/Data')
    return disk.f_bavail * disk.f_frsize / 2**30


def table():
    out = subprocess.run(['/bin/ps', '-axo', 'pid=,ppid=,pgid=,stat=,lstart=,comm='], capture_output=True, text=True,
                         errors='replace').stdout
    rows = {}
    for line in out.splitlines():
        part = line.split(None, 9)
        if len(part) == 10 and 'Z' not in part[3]:
            rows[int(part[0])] = (int(part[1]), int(part[2]), ' '.join(part[4:9]), part[9])
    return rows


class Family:
    """The command and all that comes from it, also what has lost its parent or left the group."""

    def __init__(self, leader, mark):
        self.leader, self.mark, self.seen, self.asked = leader, mark, {}, {}

    def marked(self, rows):
        """Programs that have left the group and the session still carry the mark in their environment.
        Each program is asked only once, right after it has started."""
        new = [pid for pid, row in rows.items() if self.asked.get(pid) != row[2]]
        self.asked = {pid: row[2] for pid, row in rows.items()}
        if not new:
            return set()
        out = subprocess.run(['/bin/ps', '-Eww', '-o', 'pid=,command=', '-p', ','.join(map(str, new))],
                             capture_output=True, text=True, errors='replace').stdout
        return {int(line.split(None, 1)[0]) for line in out.splitlines() if f'{MARK}={self.mark}' in line}

    def alive(self):
        rows = table()
        self.seen = {pid: born for pid, born in self.seen.items() if pid in rows and rows[pid][2] == born}
        found = set(self.seen) | self.marked(rows)
        groups = {self.leader} | {rows[pid][1] for pid in found if pid in rows}
        groups.discard(os.getpgrp())
        while True:
            more = {pid for pid, row in rows.items() if pid not in found and (row[0] in found or row[1] in groups)}
            if not more:
                break
            found |= more
            groups |= {rows[pid][1] for pid in more} - {os.getpgrp()}
        found -= {os.getpid(), os.getppid(), 0, 1}
        self.seen = {pid: rows[pid][2] for pid in found if pid in rows}
        return {pid: rows[pid][3].rsplit('/', 1)[-1] for pid in self.seen}

    def end(self):
        """Kill until nobody is left. Returns who was there and who still is."""
        first = None
        for _ in range(50):
            self.asked = {}  # a program can be asked before it has its new environment
            left = self.alive()
            first = left if first is None else {**first, **left}
            if not left:
                return first, {}
            for pid in left:
                try:
                    os.kill(pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass
            time.sleep(0.1)
        return first, left


def names(programs):
    return ', '.join(f'{name} {pid}' for pid, name in sorted(programs.items()))


def watch(options, mark, tell):
    """Runs in a session of its own, so that whatever ends the caller does not end the guard."""
    os.setsid()
    caller, why, asked = os.getppid(), None, []
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, lambda got, _: asked.append(f'asked to stop ({signal.Signals(got).name})'))
    out = open(options.log, 'wb') if options.log else None
    run = subprocess.Popen(options.command, stdin=subprocess.DEVNULL, stdout=out, stderr=out and subprocess.STDOUT,
                           start_new_session=True, env={**os.environ, MARK: mark})
    os.write(tell, f'{run.pid}\n'.encode())
    family, begun, peak = Family(run.pid, mark), time.monotonic(), 0
    while run.poll() is None:
        used = sum(footprint(pid) for pid, name in family.alive().items() if name not in BUILDS) / 2**20
        peak = max(peak, used)
        if asked:
            why = asked[0]
        elif os.getppid() != caller:
            why = 'the script that started it is gone'
        elif time.monotonic() - begun > options.seconds:
            why = f'longer than {options.seconds} s'
        elif used > options.memory_mb:
            why = f'{used:.0f} MB of memory, {options.memory_mb} allowed'
        elif free_gib() < options.stop_free:
            why = f'only {free_gib():.1f} GiB free on the disk, {options.stop_free} needed'
        if why:
            break
        time.sleep(POLL)
    took = time.monotonic() - begun
    there, left = family.end()
    code = run.wait()
    message = f'GUARD: {took:.0f} s, peak {peak:.0f} MB, ' + (f'STOPPED: {why}' if why else f'exit {code}')
    if there:
        message += f'; ended {names(there)}'
    message += f'; STILL THERE {names(left)}' if left else '; nobody is left'
    if out:
        out.write(f'\n{message}\n'.encode())
    try:
        print(message, file=sys.stderr, flush=True)
    except OSError:
        pass
    return 97 if left else 99 if why else code if code >= 0 else 128 - code


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--seconds', type=int, default=300)
    parser.add_argument('--memory-mb', type=int, default=6144)
    parser.add_argument('--start-free', type=float, default=20)
    parser.add_argument('--stop-free', type=float, default=12)
    parser.add_argument('--log')
    parser.add_argument('command', nargs=argparse.REMAINDER)
    options = parser.parse_args()
    if options.command[:1] == ['--']:
        options.command = options.command[1:]
    if not options.command:
        parser.error('no command')
    if free_gib() < options.start_free:
        print(f'GUARD: not started, {free_gib():.1f} GiB free, {options.start_free} needed', file=sys.stderr)
        return 96
    mark = uuid.uuid4().hex
    hear, tell = os.pipe()
    guard = os.fork()
    if guard == 0:
        os.close(hear)
        code = 97
        try:
            code = watch(options, mark, tell)
        except BaseException as error:  # never leave a test without its guard
            print(f'GUARD: failed, {error!r}', file=sys.stderr)
        finally:
            os._exit(code)
    os.close(tell)
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, lambda got, _: os.kill(guard, got))
    said = os.read(hear, 32).split()
    _, status = os.waitpid(guard, 0)
    code = os.WEXITSTATUS(status) if os.WIFEXITED(status) else 97
    if said and (code == 97 or not os.WIFEXITED(status)):  # the guard itself has died
        there, left = Family(int(said[0]), mark).end()
        print(f'GUARD: ended by the caller: {names(there) or "nobody"}, left: {names(left) or "nobody"}', file=sys.stderr)
        code = 97
    return code


if __name__ == '__main__':
    sys.exit(main())
