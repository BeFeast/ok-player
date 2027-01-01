#!/usr/bin/env python3
"""Replace the installed OK Player on a Mac with a finished build, with its user's agreement.

Usage: swap-macos-build.py NEW_APP --source SHA --executable-sha256 HASH --work DIR --report DIR
                           [--installed APP] [--user-agreed] [--turn]
       swap-macos-build.py --check [--installed APP] [--user-agreed]

It looks once and does not wait for a better moment:
  closed  no process runs from the installed bundle, in two looks in a row: installs, leaves it closed;
  open    one process runs. Without --user-agreed nothing is touched and the exit code is 3: ask the
          person at the Mac first. With it the player is asked to quit, never forced, and opened again.
          A player that is writing a clip or a video is not asked to quit, agreed or not.
          Nor is one whose own updater waits for its end: that one changes the same bundle.
Anything it cannot read counts as "not now".

The new bundle takes the place of the old one in a single step, so there is always an app at the
installed path. If anything fails after the quit, the old version is put back and opened again.
Only the bundle is ever rolled back; the user's files are backed up and compared, not restored.
If this script is killed (SIGKILL, power) after the quit, the player stays closed. The app in place
is then the old one or the new one, whose signature was checked beforehand but which has not been
started yet; the other one is in the work folder, under swap-…/stage.

DIR of --report receives exactly one of installed.md, not-installed.md (the old version is in place)
and needs-a-look.md. With --turn the swap first writes turn-wanted there and waits up to two minutes
for a file turn-held with the same content, which it uses up. DIR of --work, on the volume of the
installed app, keeps the backups, which are private, and the old version as a ZIP.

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
import secrets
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
# Names of the files an export or a saved video grows in, beside the chosen name.
UNFINISHED = re.compile(r"\.ok-player-[^\n]*\.partial")
UPDATER = "Contents/MacOS/okp-updater"
AGAIN, QUIT_WAIT, LATE_QUIT_WAIT, START_WAIT, STAY_UP, TURN_WAIT = 2, 15, 90, 25, 10, 120


class SwapError(Exception):
    pass


class Verdict(NamedTuple):
    case: Optional[str]          # "closed", "open", or None for "not now"
    pid: Optional[int]
    why: str


def media_item(title):
    """Which of MEDIA_MENU a menu title is. With music loaded, "Play / Pause" is "Play" or "Pause"."""
    if title in ("Play", "Pause"):
        return "Play / Pause"
    return next((name for name in MEDIA_MENU if title.startswith(name)), None)


def info(app):
    return plistlib.loads((app / "Contents/Info.plist").read_bytes())


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def stamp():
    return datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")


def log(*words):
    try:
        print(stamp(), *words, flush=True)
    except OSError:
        pass                     # a closed terminal must not change the outcome


class Mac:
    """Everything that needs a real Mac. The tests replace this class."""

    support = Path.home() / "Library/Application Support" / BUNDLE_ID

    def run(self, *args, check=False, timeout=60):
        return subprocess.run([str(a) for a in args], capture_output=True, text=True, check=check, timeout=timeout)

    sleep = staticmethod(time.sleep)
    clock = staticmethod(time.monotonic)

    @staticmethod
    def executable(pid):
        """The file a process executes, where it is now, or None. Not argv[0], which `ps` shows."""
        libc, path = ctypes.CDLL(None), ctypes.create_string_buffer(4096)
        return os.fsdecode(path.value) if libc.proc_pidpath(pid, path, len(path)) > 0 else None

    def processes(self, app):
        """PIDs of every process whose executable is inside the bundle."""
        found, unreadable = self.list_processes(app)
        if unreadable:                           # a player that is just quitting looks like this for a moment
            self.sleep(0.5)
            found, unreadable = self.list_processes(app)
        if unreadable:
            raise SwapError(f"process {unreadable[0]} may be the player, its file cannot be read")
        return found

    def list_processes(self, app):
        found, unreadable, inside = [], [], os.path.realpath(app) + "/"
        listing = self.run("ps", "-axo", "pid=,ucomm=", check=True).stdout
        if not listing.strip():
            raise SwapError("ps printed nothing")
        for line in listing.splitlines():
            pid, _, name = line.strip().partition(" ")
            path = self.executable(int(pid))
            if path is None and "ok-player" in name:
                try:
                    os.kill(int(pid), 0)
                except ProcessLookupError:
                    continue
                unreadable.append(int(pid))
            elif path and path.startswith(inside):
                found.append(int(pid))
        return found, unreadable

    def runs(self, pid, executable):
        return self.executable(pid) == os.path.realpath(executable)

    def has_test_settings(self, pid):
        return "OKP_" in self.run("ps", "-E", "-p", pid, "-o", "command=", check=True).stdout

    def writing(self, pid):
        """Two looks: between the passes of an export its file is open in no process for a moment."""
        if self.writes(pid):
            return True
        self.sleep(1)
        return self.writes(pid)

    def writes(self, pid):
        """Whether the player, or a program it started, has one of its unfinished files open. A quit would drop it."""
        pids, rows = {pid}, []
        for line in self.run("ps", "-axo", "pid=,ppid=,command=", check=True).stdout.splitlines():
            child, parent, command = line.split(None, 2)
            rows.append((int(child), int(parent), command))
        while found := {child for child, parent, _ in rows if parent in pids} - pids:
            pids |= found
        if any(child in pids and UNFINISHED.search(command) for child, _, command in rows):
            return True
        # Its exit code is 1 as soon as one of the processes has ended, so the output has to speak.
        files = self.run("/usr/sbin/lsof", "-w", "-Fn", "-p", ",".join(map(str, sorted(pids)))).stdout
        if not files.strip():
            raise SwapError("the open files of the player cannot be read")
        return bool(UNFINISHED.search(files))

    def assertions(self):
        return self.run("pmset", "-g", "assertions", check=True).stdout

    def media_open(self, pid):
        """Why media counts as open in the player, or None. Unreadable counts as open."""
        import ApplicationServices as AX

        def attribute(element, key):
            error, value = AX.AXUIElementCopyAttributeValue(element, key, None)
            if error not in (0, AX.kAXErrorNoValue, AX.kAXErrorAttributeUnsupported):
                raise SwapError(f"{key} cannot be read, error {error}")
            return value if error == 0 else None

        app = AX.AXUIElementCreateApplication(pid)
        bar, enabled = attribute(app, "AXMenuBar"), {}
        for menu in (attribute(bar, "AXChildren") or []) if bar is not None else []:
            for column in attribute(menu, "AXChildren") or []:
                for item in attribute(column, "AXChildren") or []:
                    name = media_item(attribute(item, "AXTitle") or "")
                    if name:
                        enabled[name] = attribute(item, "AXEnabled")
        if len(enabled) != len(MEDIA_MENU):
            return "the player's menu cannot be read"
        on = [name for name, value in enabled.items() if value is not False]
        if on:
            return "media is open (" + ", ".join(on) + ")"
        # With a film in the corner player those items are off, but its buttons are in the window. The video
        # decoder service is no sign: every process lists it, and it outlives the film.
        windows = attribute(app, "AXWindows")
        if not windows:
            return "no window can be read; it was started in the background, or is on another desktop"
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
        self.run("open", "-g", app, check=True)

    def signed(self, app):
        return self.run("codesign", "--verify", "--deep", "--strict", app).returncode == 0

    def requirement(self, app):
        shown = self.run("codesign", "-d", "-r-", app)
        found = re.search(r"designated => .*", shown.stdout + shown.stderr)
        if not found:
            raise SwapError(f"{app} has no designated requirement")
        return found[0]

    def copy(self, source, target):
        self.run("ditto", source, target, check=True, timeout=600)

    def exchange(self, one, other):
        """Swap two paths in one step (renamex_np with RENAME_SWAP)."""
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.renamex_np(os.fsencode(one), os.fsencode(other), ctypes.c_uint(2)):
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code), str(one))

    def archive(self, app, target):
        self.run("ditto", "-c", "-k", "--keepParent", app, target, check=True, timeout=600)

    def unpack(self, archive, target):
        self.run("ditto", "-x", "-k", archive, target, check=True, timeout=600)

    def preferences(self):
        shown = subprocess.run(["defaults", "export", BUNDLE_ID, "-"], capture_output=True, check=True, timeout=60)
        return plistlib.loads(shown.stdout)


def in_use(mac, pid):
    """Why a new version that runs must not be asked to quit on the way back, or None."""
    if mac.has_test_settings(pid):
        return "the running player has test settings, a test may own it"
    media = mac.media_open(pid)
    if media:
        return media
    if re.search(rf"\bpid {pid}\(", mac.assertions()):
        return "the player keeps the Mac awake"
    return None


def held_by_updater(app):
    """The commit of the build that the player's own updater has ready beside the app, or None."""
    try:
        staged, = app.parent.glob(f".okp-update-*/{app.name}")
        return info(staged).get("OKPSourceSHA")
    except (OSError, ValueError):
        return None


def decide(mac, app, old_source, agreed, source=None):
    """Whether the bundle may be replaced right now. Any error or unknown answer means no."""
    try:
        if info(app).get("OKPSourceSHA") != old_source:
            return Verdict(None, None, "the installed bundle was replaced by something else")
        pids = mac.processes(app)
        if not pids:
            return Verdict("closed", None, "OK Player is not running")
        if any(mac.runs(pid, app / UPDATER) for pid in pids):
            held = held_by_updater(app)
            if held and held == source:
                return Verdict(None, None, "the player's own updater holds this build and installs it at the quit")
            return Verdict(None, None, "the player's own updater waits for the quit with "
                           + (f"another build, {held}" if held else "a build that cannot be read"))
        if len(pids) > 1:
            return Verdict(None, None, f"{len(pids)} processes run from the installed bundle")
        if mac.has_test_settings(pids[0]):
            return Verdict(None, None, "the running player has test settings, a test may own it")
        if not agreed:
            return Verdict(None, None, "OK Player is open: ask its user, then run again with --user-agreed")
        if mac.writing(pids[0]):
            return Verdict(None, None, "the player is writing a clip or a video, a quit would drop it")
        return Verdict("open", pids[0], "its user agreed")
    except Exception as error:
        return Verdict(None, None, f"the check failed: {error!r}")


class Swap:
    def __init__(self, mac, new, app, source, executable, work, report, agreed=False, turn=False):
        self.mac, self.new, self.app = mac, new, app
        self.source, self.executable, self.agreed, self.turn = source, executable, agreed, turn
        self.report = report
        self.old = info(app)
        self.version = info(new)["CFBundleVersion"]
        work.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix=f"swap-{self.version}-", dir=work))
        self.stage = self.work / "stage" / app.name      # after the exchange the old version is here
        self.finished = False
        self.places = None                               # inodes of (installed, stage) before the exchange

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

    def finish(self, name, lines):
        """The one result of this run."""
        if not self.finished:
            self.finished = True
            self.write(name, "\n".join(lines))
            log(name, lines[0])

    def not_installed(self, why, *notes, unclear=False):
        try:
            now = info(self.app)
            found = f"{now['CFBundleVersion']}, OKPSourceSHA `{now.get('OKPSourceSHA')}`"
        except Exception as error:
            found, unclear = f"cannot be read: {error!r}", True
        title = "Needs a look" if unclear else "Not installed"
        if not unclear:
            kept = self.drop_new_copy()
            notes = [*notes, *([f"- **Still there:** `{self.stage}`, {kept}"] if kept else [])]
        self.finish("needs-a-look.md" if unclear else "not-installed.md",
                    [f"# {title}: OK Player {self.version}", "", f"- {stamp()}: {why}",
                     f"- Installed bundle now: {found}", *notes])
        return False

    def drop_new_copy(self):
        """Delete the build that was not installed: macOS may open a spare copy with a higher number.

        Only that build, and only when nothing runs from it. Returns why it was kept, or None.
        """
        try:
            if not self.stage.exists():
                return None
            if self.places and self.stage.stat().st_ino != self.places[1]:
                return "it is not the build this swap brought"
            if self.mac.processes(self.stage):
                return "a player runs from it"
            shutil.rmtree(self.stage)
        except Exception as error:
            return f"it could not be deleted: {error}"
        return None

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
        if not self.mac.signed(self.app):
            raise SwapError("the installed app has no valid signature, so there is nothing to go back to")
        self.requirement = self.mac.requirement(self.app)
        self.stage.parent.mkdir()
        self.mac.copy(self.new, self.stage)
        self.verify(self.stage)
        # Another requirement would cost the user the Keychain entry and in-app updates.
        if self.mac.requirement(self.stage) != self.requirement:
            raise SwapError("the new build is signed with another identity")
        self.places = self.inodes()

    def inodes(self):
        return self.app.stat().st_ino, self.stage.stat().st_ino

    def trade(self, expected):
        """Exchange the two bundles, only when each is where it should be, before and after."""
        if self.inodes() != expected:
            raise SwapError("something else was installed meanwhile")
        self.mac.exchange(self.stage, self.app)
        if self.inodes() != expected[::-1]:
            raise SwapError("something else was installed in the moment of the exchange")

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
        while True:
            try:
                if not self.mac.processes(self.app):
                    return True
            except Exception as error:           # unknown is not gone
                log("cannot list the processes:", error)
            if self.mac.clock() >= end:
                return False
            self.mac.sleep(0.5)

    def started(self, app):
        """PID once the player itself, no helper, runs from this bundle and stays up, else None."""
        def player():
            return next((pid for pid in self.mac.processes(app) if self.mac.runs(pid, app / PLAYER)), None)

        end = self.mac.clock() + START_WAIT
        while self.mac.clock() < end:
            pid = player()
            if pid:
                self.mac.sleep(STAY_UP)
                return pid if player() == pid else None
            self.mac.sleep(0.5)
        return None

    def running(self, app):
        """PIDs, or None when they cannot be listed."""
        try:
            return self.mac.processes(app)
        except Exception as error:
            log("cannot list the processes:", error)
            return None

    def reopen(self, app):
        if not self.running(app):                # `open` only activates a player that runs already
            self.mac.open(app)
        return self.started(app)

    # the swap ----------------------------------------------------------------
    def look(self):
        verdict = decide(self.mac, self.app, self.old.get("OKPSourceSHA"), self.agreed, self.source)
        if verdict.case and self.running(self.stage) != []:
            return Verdict(None, None, "the waiting copy of the new build runs, or that cannot be ruled out")
        return verdict

    def install(self):
        """True: installed. False: not installed, reported."""
        verdict = self.look()
        if verdict.case == "closed":             # a player that is just starting shows up in the second look
            self.mac.sleep(AGAIN)
            verdict = self.look()
        if not verdict.case:
            return self.not_installed(verdict.why)
        if self.turn and not self.has_turn():
            return self.not_installed(f"no turn was given within {TURN_WAIT} s")
        before = self.backup(Path(tempfile.mkdtemp(prefix="state-", dir=self.work)).name + "/before")      # mode 700
        verdict = self.look()                    # again, right before the quit
        if not verdict.case:
            shutil.rmtree(before.parent)
            return self.not_installed(verdict.why)
        was_open = verdict.case == "open"
        log("swap starts:", verdict.why)
        # An ordinary stop waits until there is a player again; every command below has a time limit.
        handlers = {name: signal.signal(name, signal.SIG_IGN) for name in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
        try:
            return self.replace(verdict, was_open, before)
        finally:
            for name, handler in handlers.items():
                signal.signal(name, handler)

    def replace(self, verdict, was_open, before):
        self.accepted = False                    # whether the new version passed its checks in place
        try:
            if was_open:
                self.mac.quit(verdict.pid)
                if not self.gone(QUIT_WAIT):
                    # Something holds it, perhaps a question to the user. Never forced.
                    late = self.gone(LATE_QUIT_WAIT)
                    pid = self.reopen(self.app) if late else None
                    return self.not_installed("OK Player did not quit when asked, and was not forced",
                                              "- It still runs. If it quits later, nobody opens it again" if not late
                                              else f"- It quit later and was opened again, PID {pid}" if pid
                                              else "- It quit later and did not open again", unclear=not pid)
            closed = self.backup(f"{before.parent.name}/after-quit") if was_open else before
            if self.mac.processes(self.app):
                raise SwapError("OK Player was opened again before the swap")
            if info(self.app).get("OKPSourceSHA") != self.old.get("OKPSourceSHA"):
                raise SwapError("the installed bundle was replaced while the player quit")
            self.trade(self.places)
            if self.mac.processes(self.stage):
                raise SwapError("OK Player was opened in the moment of the swap")
            self.verify(self.app)
            if self.mac.requirement(self.app) != self.requirement:
                raise SwapError("the installed build has another designated requirement")
            self.accepted = True
            pid = self.reopen(self.app) if was_open else None
            if was_open and not pid:
                raise SwapError("the new version did not start and stay up")
            if self.inodes() != self.places[::-1]:
                raise SwapError("something else was installed right after the exchange")
        except Exception as error:
            return self.roll_back(error, was_open, before)
        self.report_installed(verdict, pid, before, closed)
        return True

    def roll_back(self, error, was_open, before):
        why, notes, unclear = str(error) or repr(error), [], False
        try:
            places = self.inodes()               # what is where, not what was meant to be
            if places == self.places[::-1]:
                for pid in self.mac.processes(self.app):
                    busy = in_use(self.mac, pid)
                    if busy:
                        raise SwapError(f"the new version runs and was left alone: {busy}")
                    self.mac.quit(pid)
                if not self.gone(QUIT_WAIT + LATE_QUIT_WAIT):
                    raise SwapError("the new version was asked to quit and still runs; if it quits later, "
                                    "nobody opens it again")
                self.trade(places)
                if not self.mac.signed(self.app):
                    raise SwapError("the old version is back, but its signature is not valid")
                notes.append("- The old version is back, signature valid")
            elif places[0] == self.places[0]:
                notes.append("- The installed bundle was not touched")
            elif places[1] == self.places[1]:
                notes.append("- Something else was installed meanwhile and was kept")
            else:
                raise SwapError("the two versions are not where this swap put them; nothing was deleted")
        except Exception as second:
            unclear = True
            notes += [f"- Going back failed: {second}", f"- The other version is in `{self.stage}`"]
        if was_open:
            try:
                app = self.where_to_open()
                pid = self.reopen(app)
                unclear = unclear or not pid
                notes.append(f"- The player runs from `{app}`, PID {pid}" if pid
                             else f"- **No running player was seen** after opening `{app}`")
            except Exception as second:
                unclear = True
                notes.append(f"- **Opening the player again failed:** {second}")
        try:
            notes.append(f"- User's files against the backup: {self.changes(before)}")
        except Exception as second:
            notes.append(f"- The user's files were not compared: {second}")
        return self.not_installed(why, *notes, f"- Backup: `{before}`", unclear=unclear)

    def where_to_open(self):
        """The installed app, unless that is the new version, it does not run, and the old one is at hand."""
        if self.inodes() != self.places[::-1]:
            return self.app
        running = self.running(self.app)
        # Unknown: a second player beside a running one is worse than activating a version that passed its checks.
        return self.app if running or running is None and self.accepted else self.stage

    def report_installed(self, verdict, pid, before, closed):
        """The new version is in place: from here on a failure is a note, never a rollback."""
        lines = [f"# Installed: OK Player {self.version}", "",
                 f"- {stamp()}, player {verdict.case}: {verdict.why}",
                 f"- Before: {self.old['CFBundleVersion']}, OKPSourceSHA `{self.old.get('OKPSourceSHA')}`",
                 f"- Now: OKPSourceSHA `{self.source}`, executable SHA-256 `{self.executable}`",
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
        try:
            if self.app.stat().st_ino != self.places[1]:
                lines.append("- **Replaced since then** by something else")
        except OSError as error:
            lines.append(f"- **The installed bundle cannot be read any more:** {error}")
        self.finish("installed.md", lines)

    def keep_previous(self):
        """Keep the old version as a ZIP: macOS opens files with the copy that has the highest number."""
        if self.mac.processes(self.stage):
            raise SwapError("a player runs from it")
        target = self.work / f"OK-Player-{self.old['CFBundleVersion']}.zip"
        self.mac.archive(self.stage, target)
        with tempfile.TemporaryDirectory(dir=self.work) as scratch:
            self.mac.unpack(target, scratch)
            copy = Path(scratch) / self.stage.name
            if not self.mac.signed(copy) or digest(copy / PLAYER) != digest(self.stage / PLAYER):
                raise SwapError("the ZIP does not give the old version back")
        if self.stage.stat().st_ino != self.places[0] or self.mac.processes(self.stage):
            raise SwapError("it changed or was opened meanwhile")
        shutil.rmtree(self.stage)
        return target

    # the turn ----------------------------------------------------------------
    def has_turn(self):
        """Ask whoever hands out installations on this Mac."""
        wanted = f"{self.version} {self.source} {secrets.token_hex(16)}"
        self.write("turn-wanted", wanted)
        end = self.mac.clock() + TURN_WAIT
        while self.mac.clock() < end:
            try:
                (self.report / ".swap-watch").write_text(stamp())      # refreshes a cached network listing
                if (self.report / "turn-held").read_text().strip() == wanted:
                    (self.report / "turn-held").unlink()
                    (self.report / "turn-wanted").unlink(missing_ok=True)
                    return True
            except OSError:
                pass
            self.mac.sleep(2)
        try:
            (self.report / "turn-wanted").unlink(missing_ok=True)
        except OSError:
            pass
        return False


def main(argv, mac=None):
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("new", nargs="?", type=Path)
    parser.add_argument("--source", help="OKPSourceSHA the new build must have")
    parser.add_argument("--executable-sha256", help="SHA-256 of its ok-player executable, from the verification")
    parser.add_argument("--work", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--installed", type=Path, default=Path.home() / "Applications/OK Player.app")
    parser.add_argument("--user-agreed", action="store_true",
                        help="the person at the Mac agreed that the open player quits and opens again")
    parser.add_argument("--turn", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv[1:])
    mac, swap = mac or Mac(), None
    try:
        app = args.installed.absolute()
        if args.check:
            verdict = decide(mac, app, info(app).get("OKPSourceSHA"), args.user_agreed)
            print(f"{verdict.case or 'not now'}: {verdict.why}")
            return 0
        if not all((args.new, args.source, args.executable_sha256, args.work, args.report)):
            parser.error("NEW_APP, --source, --executable-sha256, --work and --report are required")
        if any((args.report / name).exists() for name in ("installed.md", "not-installed.md", "needs-a-look.md")):
            raise SwapError("this report folder already holds a result")
        swap = Swap(mac, args.new.absolute(), app, args.source, args.executable_sha256,
                    args.work.absolute(), args.report.absolute(), args.user_agreed, args.turn)
        swap.prepare()
        return 0 if swap.install() else 3
    except (SwapError, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"swap-macos-build: {error}", file=sys.stderr)
        if swap:
            swap.not_installed(f"stopped by an error before anything was changed: {error}")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
