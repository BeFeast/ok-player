#!/usr/bin/env python3
"""Replace the installed OK Player on a Mac with a finished build, without disturbing its user.

Usage: swap-macos-build.py NEW_APP --source SHA --executable-sha256 HASH --work DIR --report DIR
                           [--installed APP] [--idle SECONDS] [--turn]
       swap-macos-build.py --check [--installed APP]

It waits, without a time limit, for one of two moments:
  closed  no process runs from the installed bundle, in two looks in a row;
  open    one process runs, nobody has touched the Mac for --idle seconds (600), the player has
          no media open, not even paused, and no other app plays sound or video.
Anything it cannot read counts as "not now". A player that is open is asked to quit, never forced.

The new bundle takes the place of the old one in a single step, so there is always an app at the
installed path. If anything fails after the quit, the old version is put back and opened again.
Only the bundle is ever rolled back; the user's files are backed up and compared, not restored.

DIR of --report receives waiting.md (the player is open, the build is ready), then installed.md or
not-installed.md. With --turn the swap first writes turn-wanted there and waits up to two minutes
for a file turn-held with the same content; without it, it goes on watching. DIR of --work, on the
volume of the installed app, keeps the backups, which are private, and the old version as a ZIP.

--check prints what the script would decide now and changes nothing.
Needs pyobjc and, to read the player's menu, the Accessibility permission.
"""
import argparse
import ctypes
import datetime
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple, Optional

BUNDLE_ID = "uk.oklabs.ok-player"
PLAYER = "Contents/MacOS/ok-player"
MEDIA_MENU = ("Close media", "Play / Pause", "Seek Forward", "Media info")
MEDIA_CONTROL = re.compile(r"(Close Media|Return to video|Expand Mini-Player|Seek|Pause|Mute|Unmute)\b")
PLAYBACK = re.compile(r"Playing audio|Video Wake Lock|com\.apple\.audio\.\S*\.context", re.I)
EVERY, QUIT_WAIT, LATE_QUIT_WAIT, START_WAIT, STAY_UP, TURN_WAIT = 15, 15, 90, 25, 10, 120


class SwapError(Exception):
    pass


class Verdict(NamedTuple):
    case: Optional[str]          # "closed", "open", or None for "not now"
    pid: Optional[int]
    why: str
    replaced: bool = False       # the installed bundle is not the one the swap was started for


def info(app):
    return plistlib.loads((app / "Contents/Info.plist").read_bytes())


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def stamp():
    return datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")


def log(*words):
    print(stamp(), *words, flush=True)


class Mac:
    """Everything that needs a real Mac. The tests replace this class."""

    support = Path.home() / "Library/Application Support" / BUNDLE_ID

    def run(self, *args, check=False):
        return subprocess.run([str(a) for a in args], capture_output=True, text=True, check=check)

    sleep = staticmethod(time.sleep)
    clock = staticmethod(time.monotonic)

    def processes(self, app):
        """PIDs of every process whose executable is inside the bundle."""
        listing = self.run("ps", "-axo", "pid=,comm=", check=True).stdout
        if not listing:
            raise SwapError("ps printed nothing")
        rows = (line.strip().partition(" ") for line in listing.splitlines())
        return [int(pid) for pid, _, path in rows if path.strip().startswith(f"{app}/")]

    def idle_seconds(self):
        found = re.search(r'"HIDIdleTime" = (\d+)', self.run("ioreg", "-c", "IOHIDSystem", "-d", "4").stdout)
        if not found:
            raise SwapError("no HIDIdleTime")
        return int(found[1]) / 1e9

    def has_test_settings(self, pid):
        return "OKP_" in self.run("ps", "-E", "-p", pid, "-o", "command=", check=True).stdout

    def assertions(self):
        return self.run("pmset", "-g", "assertions", check=True).stdout

    def media_open(self, pid):
        """Why media counts as open in the player, or None. Unreadable counts as open."""
        import ApplicationServices as AX

        def attribute(element, key):
            error, value = AX.AXUIElementCopyAttributeValue(element, key, None)
            return value if error == 0 else None

        app = AX.AXUIElementCreateApplication(pid)
        bar, enabled = attribute(app, "AXMenuBar"), {}
        for menu in (attribute(bar, "AXChildren") or []) if bar is not None else []:
            for column in attribute(menu, "AXChildren") or []:
                for item in attribute(column, "AXChildren") or []:
                    title = attribute(item, "AXTitle") or ""
                    for name in MEDIA_MENU:
                        if title.startswith(name):
                            enabled[name] = attribute(item, "AXEnabled")
        if len(enabled) != len(MEDIA_MENU):
            return "the player's menu cannot be read"
        on = [name for name, value in enabled.items() if value is not False]
        if on:
            return "media is open (" + ", ".join(on) + ")"
        # With a film in the corner player those items are off, so look at the decoder and the windows too.
        services = self.run("launchctl", "print", f"pid/{pid}")
        if services.returncode or "videodecoder" in services.stdout:
            return "a video decoder is loaded, or cannot be ruled out"
        windows = attribute(app, "AXWindows")
        if not windows:
            return "no window can be read"
        queue, seen = [(window, 0) for window in windows], 0
        while queue:
            element, depth = queue.pop()
            seen += 1
            if seen > 4000 or depth > 30:
                return "the window is too large to read"
            for key in ("AXTitle", "AXDescription", "AXHelp"):
                text = attribute(element, key)
                if isinstance(text, str) and MEDIA_CONTROL.match(text):
                    return f"a player is on the page ({text[:40]})"
            queue += [(child, depth + 1) for child in attribute(element, "AXChildren") or []]
        return None

    def quit(self, pid):
        """An ordinary Quit, as from the menu."""
        import AppKit

        app = AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(pid)
        if app:
            app.terminate()

    def open(self, app):
        self.run("open", "-g", app)

    def runs(self, pid, executable):
        """Whether the process really executes this file, by inode, not by path."""
        inode = str(executable.stat().st_ino)
        rows = (line.split() for line in self.run("lsof", "-nP", "-p", pid).stdout.splitlines()[1:])
        return any(len(row) > 7 and row[3] == "txt" and inode in row for row in rows)

    def signed(self, app):
        return self.run("codesign", "--verify", "--deep", "--strict", app).returncode == 0

    def requirement(self, app):
        shown = self.run("codesign", "-d", "-r-", app)
        found = re.search(r"designated => .*", shown.stdout + shown.stderr)
        if not found:
            raise SwapError(f"{app} has no designated requirement")
        return found[0]

    def copy(self, source, target):
        self.run("ditto", source, target, check=True)

    def exchange(self, one, other):
        """Swap two paths in one step (renamex_np with RENAME_SWAP)."""
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.renamex_np(os.fsencode(one), os.fsencode(other), ctypes.c_uint(2)):
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code), str(one))

    def archive(self, app, target):
        self.run("ditto", "-c", "-k", "--keepParent", app, target, check=True)

    def unpack(self, archive, target):
        self.run("ditto", "-x", "-k", archive, target, check=True)

    def preferences(self):
        shown = subprocess.run(["defaults", "export", BUNDLE_ID, "-"], capture_output=True, check=True)
        return plistlib.loads(shown.stdout)


def decide(mac, app, old_source, idle_needed):
    """Whether the bundle may be replaced right now. Any error or unknown answer means no."""
    try:
        if info(app).get("OKPSourceSHA") != old_source:
            return Verdict(None, None, "the installed bundle was replaced by something else", True)
        pids = mac.processes(app)
        if not pids:
            return Verdict("closed", None, "OK Player is not running")
        if len(pids) > 1:
            return Verdict(None, None, f"{len(pids)} processes run from the installed bundle")
        pid = pids[0]
        if mac.has_test_settings(pid):
            return Verdict(None, None, "the running player has test settings, a test may own it")
        idle = mac.idle_seconds()
        if idle < idle_needed:
            return Verdict(None, None, "the Mac is in use")
        media = mac.media_open(pid)
        if media:
            return Verdict(None, None, media)
        assertions = mac.assertions()
        if re.search(rf"\bpid {pid}\(", assertions):
            return Verdict(None, None, "the player keeps the Mac awake")
        if PLAYBACK.search(assertions):
            return Verdict(None, None, "another app plays sound or video")
        return Verdict("open", pid, f"no input for {idle:.0f} s, nothing open, nothing plays")
    except Exception as error:
        return Verdict(None, None, f"the check failed: {error!r}")


class Swap:
    def __init__(self, mac, new, app, source, executable, work, report, idle=600, turn=False):
        self.mac, self.new, self.app = mac, new, app
        self.source, self.executable, self.idle, self.turn = source, executable, idle, turn
        self.report = report
        self.old = info(app)
        self.version = info(new)["CFBundleVersion"]
        work.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix=f"swap-{self.version}-", dir=work))
        self.stage = self.work / "stage" / app.name      # after the exchange the old version is here

    # reports -----------------------------------------------------------------
    def write(self, name, text):
        """Write a report here first, then to the shared folder, which may be away for a moment."""
        for folder in (self.work, self.report):
            try:
                temporary = folder / f".{name}.tmp"
                temporary.write_text(text.rstrip() + "\n")
                os.replace(temporary, folder / name)
            except OSError as error:
                log(f"{name} was not written to {folder}: {error}")

    def not_installed(self, why, *more):
        now = info(self.app)
        lines = [f"# Not installed: OK Player {self.version}", "", f"- {stamp()}: {why}",
                 f"- Installed bundle: {now['CFBundleVersion']}, OKPSourceSHA `{now.get('OKPSourceSHA')}`", *more]
        self.write("not-installed.md", "\n".join(lines))
        log("not installed:", why)
        return False

    # preparation -------------------------------------------------------------
    def verify(self, app):
        if not self.mac.signed(app):
            raise SwapError("the signature of the new build is not valid")
        if info(app).get("OKPSourceSHA") != self.source:
            raise SwapError("the new build is not from the expected commit")
        if digest(app / PLAYER) != self.executable:
            raise SwapError("the executable differs from the verified build")

    def prepare(self):
        if self.work.stat().st_dev != self.app.parent.stat().st_dev:
            raise SwapError("--work must be on the volume of the installed app")
        if info(self.new).get("CFBundleIdentifier") != self.old.get("CFBundleIdentifier"):
            raise SwapError("the new build has another bundle identifier")
        self.requirement = self.mac.requirement(self.app)
        self.stage.parent.mkdir()
        self.mac.copy(self.new, self.stage)
        self.verify(self.stage)
        # Another requirement would cost the user the Keychain entry and in-app updates.
        if self.mac.requirement(self.stage) != self.requirement:
            raise SwapError("the new build is signed with another identity")

    # the user's files --------------------------------------------------------
    def backup(self, name):
        target = self.work / name
        target.mkdir(mode=0o700)
        for entry in self.mac.support.iterdir():
            if entry.is_file():
                shutil.copy2(entry, target / entry.name)
        (target / "preferences.plist").write_bytes(plistlib.dumps(self.mac.preferences()))
        return target

    def changes(self, backup):
        found = []
        for saved in sorted(backup.iterdir()):
            live = self.mac.support / saved.name
            if saved.name == "preferences.plist":
                before, after = plistlib.loads(saved.read_bytes()), self.mac.preferences()
                keys = sorted(k for k in {*before, *after} if before.get(k) != after.get(k))
                if keys:
                    found.append("preferences changed: " + ", ".join(keys))
            elif not live.exists():
                found.append(f"{saved.name} is missing")
            elif live.read_bytes() != saved.read_bytes():
                found.append(f"{saved.name} changed" + self.history_change(saved, live))
        return "; ".join(found) or "identical"

    @staticmethod
    def history_change(saved, live):
        if saved.name != "history.json":
            return ""
        before, after = (json.loads(path.read_bytes())["files"] for path in (saved, live))
        return f" ({len(before.keys() - after.keys())} entries lost, {len(after.keys() - before.keys())} added)"

    # processes ---------------------------------------------------------------
    def gone(self, seconds):
        end = self.mac.clock() + seconds
        while self.mac.processes(self.app):
            if self.mac.clock() >= end:
                return False
            self.mac.sleep(0.5)
        return True

    def started(self):
        """PID once the installed executable runs and stays up, else None."""
        end = self.mac.clock() + START_WAIT
        while self.mac.clock() < end:
            pids = self.mac.processes(self.app)
            if pids:
                self.mac.sleep(STAY_UP)
                stays = pids[0] in self.mac.processes(self.app)
                return pids[0] if stays and self.mac.runs(pids[0], self.app / PLAYER) else None
            self.mac.sleep(0.5)
        return None

    def reopen(self):
        if not self.mac.processes(self.app):
            self.mac.open(self.app)
        return self.started()

    # the swap ----------------------------------------------------------------
    def look(self):
        return decide(self.mac, self.app, self.old.get("OKPSourceSHA"), self.idle)

    def attempt(self):
        """True: installed. False: gave up, reported. None: not now, keep watching."""
        if not self.look().case:
            return None
        backups = Path(tempfile.mkdtemp(prefix="state-", dir=self.work)).name      # mode 700
        before = self.backup(f"{backups}/before")
        verdict = self.look()                    # again, right before the quit
        if not verdict.case:
            log("not now:", verdict.why)
            shutil.rmtree(before.parent)
            return None
        was_open = verdict.case == "open"
        log("swap starts:", verdict.why)
        for name in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            signal.signal(name, signal.SIG_IGN)
        exchanged = False
        try:
            if was_open:
                self.mac.quit(verdict.pid)
                if not self.gone(QUIT_WAIT):
                    # Something holds it, perhaps a question to the user. Never forced.
                    late = self.gone(LATE_QUIT_WAIT)
                    pid = self.reopen() if late else None
                    return self.not_installed("OK Player did not quit when asked, and was not forced",
                                              *([f"- It quit later and was opened again, PID {pid}"] if late else []))
            closed = self.backup(f"{backups}/after-quit") if was_open else before
            if self.mac.processes(self.app):
                raise SwapError("OK Player was opened again before the swap")
            if info(self.app).get("OKPSourceSHA") != self.old.get("OKPSourceSHA"):
                raise SwapError("the installed bundle was replaced while the player quit")
            self.mac.exchange(self.stage, self.app)
            exchanged = True
            self.verify(self.app)
            if self.mac.requirement(self.app) != self.requirement:
                raise SwapError("the installed build has another designated requirement")
            pid = self.reopen() if was_open else None
            if was_open and not pid:
                raise SwapError("the new version did not start and stay up")
        except Exception as error:
            return self.roll_back(error, exchanged, was_open, before)
        self.report_installed(verdict, pid, before, closed)
        return True

    def roll_back(self, error, exchanged, was_open, before):
        why, notes = str(error) or repr(error), []
        try:
            if exchanged:
                for pid in self.mac.processes(self.app):
                    self.mac.quit(pid)
                if not self.gone(QUIT_WAIT):
                    # Never pull the bundle from under a player that somebody may be using.
                    return self.not_installed(why, "- **Needs a look:** the new version runs and did not quit, so it "
                                              f"was left in place. The old version is in `{self.stage}`")
                self.mac.exchange(self.stage, self.app)
                shutil.rmtree(self.stage, ignore_errors=True)
                notes.append("- The old version is back, signature "
                             + ("valid" if self.mac.signed(self.app) else "**not valid**"))
            else:
                notes.append("- The installed bundle was not touched")
        except Exception as second:
            notes.append(f"- **Needs a look:** putting the old version back failed: {second!r}. "
                         f"Look in `{self.stage}`")
        if was_open:
            try:
                pid = self.reopen()
                notes.append(f"- Opened again, PID {pid}" if pid else "- **Needs a look:** the player did not open again")
            except Exception as second:
                notes.append(f"- **Needs a look:** opening the player again failed: {second!r}")
        try:
            notes.append(f"- User's files against the backup: {self.changes(before)}")
        except Exception as second:
            notes.append(f"- The user's files were not compared: {second!r}")
        return self.not_installed(why, *notes, f"- Backup: `{before}`")

    def report_installed(self, verdict, pid, before, closed):
        """The new version is in place: from here on a failure is a note, never a rollback."""
        now = info(self.app)
        lines = [f"# Installed: OK Player {now['CFBundleVersion']}", "",
                 f"- {stamp()}, player {verdict.case}: {verdict.why}",
                 f"- Before: {self.old['CFBundleVersion']}, OKPSourceSHA `{self.old.get('OKPSourceSHA')}`",
                 f"- Now: OKPSourceSHA `{now['OKPSourceSHA']}`, executable SHA-256 `{self.executable}`",
                 "- Signature valid, designated requirement unchanged",
                 f"- Opened again in the background, PID {pid}; the process runs the installed executable" if pid
                 else "- It was closed and was left closed"]
        for title, backup in (("just before", before), *([("after the old version quit", closed)] if pid else [])):
            try:
                lines.append(f"- User's files against the copy taken {title}: {self.changes(backup)}")
            except Exception as error:
                lines.append(f"- **Not compared** with the copy taken {title}: {error!r}")
        try:
            lines.append(f"- Previous version, checked: `{self.keep_previous()}`")
        except Exception as error:
            lines.append(f"- **Previous version is still an app**, `{self.stage}`; macOS may open it instead: {error!r}")
        lines.append(f"- Backup of the user's files, private: `{before}`")
        self.write("installed.md", "\n".join(lines))
        log("installed", now["CFBundleVersion"])

    def keep_previous(self):
        """Keep the old version as a ZIP: macOS opens files with the copy that has the highest number."""
        target = self.work / f"OK-Player-{self.old['CFBundleVersion']}.zip"
        self.mac.archive(self.stage, target)
        with tempfile.TemporaryDirectory(dir=self.work) as scratch:
            self.mac.unpack(target, scratch)
            copy = Path(scratch) / self.stage.name
            if not self.mac.signed(copy) or digest(copy / PLAYER) != digest(self.stage / PLAYER):
                raise SwapError("the ZIP does not give the old version back")
        shutil.rmtree(self.stage)
        return target

    # waiting -----------------------------------------------------------------
    def has_turn(self):
        """Ask whoever hands out installations on this Mac."""
        wanted = f"{self.version} {self.source} {stamp()} {os.getpid()}"
        self.write("turn-wanted", wanted)
        end = self.mac.clock() + TURN_WAIT
        while self.mac.clock() < end:
            try:
                (self.report / ".swap-watch").write_text(stamp())      # refreshes a cached network listing
                if (self.report / "turn-held").read_text().strip() == wanted:
                    return True
            except OSError:
                pass
            self.mac.sleep(2)
        try:
            (self.report / "turn-wanted").unlink(missing_ok=True)
        except OSError:
            pass
        log("no turn within", TURN_WAIT, "s")
        return False

    def watch(self):
        closed = replaced = 0
        last, told = None, False
        while True:
            verdict = self.look()
            closed = closed + 1 if verdict.case == "closed" else 0
            replaced = replaced + 1 if verdict.replaced else 0
            if replaced > 1:
                return self.not_installed(verdict.why)
            if verdict.why != last:
                log(verdict.case or "waiting:", verdict.why)
                last = verdict.why
            if verdict.case == "open" or closed > 1:
                if not self.turn or self.has_turn():
                    done = self.attempt()
                    if done is not None:
                        return done
                closed = 0
            elif not verdict.case and not verdict.replaced and not told:
                self.write("waiting.md", f"# Ready: OK Player {self.version}\n\n- OKPSourceSHA `{self.source}`\n"
                           f"- {stamp()}: waits because {verdict.why}\n"
                           "- It is installed when the player is closed, or when nobody uses the Mac and nothing plays")
                told = True
            self.mac.sleep(EVERY)


def main(argv, mac=None):
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("new", nargs="?", type=Path)
    parser.add_argument("--source", help="OKPSourceSHA the new build must have")
    parser.add_argument("--executable-sha256", help="SHA-256 of its ok-player executable, from the verification")
    parser.add_argument("--work", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--installed", type=Path, default=Path.home() / "Applications/OK Player.app")
    parser.add_argument("--idle", type=float, default=600)
    parser.add_argument("--turn", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv[1:])
    mac, swap = mac or Mac(), None
    try:
        app = args.installed.absolute()
        if args.check:
            verdict = decide(mac, app, info(app).get("OKPSourceSHA"), args.idle)
            print(f"{verdict.case or 'not now'}: {verdict.why}")
            return 0
        if not all((args.new, args.source, args.executable_sha256, args.work, args.report)):
            parser.error("NEW_APP, --source, --executable-sha256, --work and --report are required")
        if (args.report / "installed.md").exists() or (args.report / "not-installed.md").exists():
            raise SwapError("this report folder already holds a result")
        swap = Swap(mac, args.new.absolute(), app, args.source, args.executable_sha256,
                    args.work.absolute(), args.report.absolute(), args.idle, args.turn)
        swap.prepare()
        return 0 if swap.watch() else 3
    except (SwapError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"swap-macos-build: {error}", file=sys.stderr)
        if swap:
            swap.not_installed(f"stopped by an error before anything was changed: {error}")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
