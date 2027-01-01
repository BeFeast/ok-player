#!/usr/bin/env python3
"""The macOS build swap: when it may start, and that every failure leaves a working player.

Real folders, a pretended Mac. A bundle is a directory with an Info.plist and an executable.
"""
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().parents[1] / "swap-macos-build.py"
spec = importlib.util.spec_from_file_location("swap_macos_build", SCRIPT)
swap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(swap)
swap.log = lambda *words: None

OLD, NEW = "a" * 40, "b" * 40


class FakeMac:
    def __init__(self, root):
        self.support = root / "support"
        self.support.mkdir()
        (self.support / "history.json").write_text(json.dumps({"files": {"film": 1, "song": 2}}))
        (self.support / "settings.json").write_text("{}")
        self.prefs = {"volume": 19}
        self.now = 0.0
        self.running, self.next_pid = {}, 100      # pid -> source of the version it runs
        self.updaters = set()                      # those of them that are its updater
        self.helpers = set()                       # pids that are not the player itself
        self.files = {}                            # pid -> inode of its executable
        self.media, self.asserted, self.testing, self.exports = None, "", False, False
        self.quits, self.opened, self.events = True, [], {}
        self.broken_start, self.invalid, self.identity = set(), set(), {}
        self.quit_calls = 0

    def sleep(self, seconds):
        self.now += seconds
        for at in sorted(self.events):
            if at <= self.now:
                self.events.pop(at)()

    def clock(self):
        return self.now

    def processes(self, app):
        """As on a Mac: the path follows the file, so a process moves with its bundle."""
        inode = (app / swap.PLAYER).stat().st_ino if (app / swap.PLAYER).exists() else None
        return [pid for pid in self.running if self.files[pid] == inode]

    def start(self, app):
        self.next_pid += 1
        self.running[self.next_pid] = swap.info(app)["OKPSourceSHA"]
        self.files[self.next_pid] = (app / swap.PLAYER).stat().st_ino

    def has_test_settings(self, pid):
        return self.testing

    def writing(self, pid):
        return self.exports

    def assertions(self):
        return self.asserted

    def media_open(self, pid):
        return self.media

    def quit(self, pid):
        self.quit_calls += 1
        if self.quits:
            self.running.pop(pid, None)

    def open(self, app):
        source = swap.info(app)["OKPSourceSHA"]
        self.opened.append(source)
        if source not in self.broken_start:
            self.start(app)

    def runs(self, pid, executable):
        if executable.name == "okp-updater":
            return pid in self.updaters
        return pid not in self.helpers and self.files[pid] == executable.stat().st_ino

    def signed(self, app):
        return swap.info(app)["OKPSourceSHA"] not in self.invalid

    def requirement(self, app):
        return self.identity.get(swap.info(app)["OKPSourceSHA"], "designated => ours")

    def copy(self, source, target):
        shutil.copytree(source, target)

    def exchange(self, one, other):
        spare = one.with_name("spare")
        one.rename(spare)
        other.rename(one)
        spare.rename(other)

    def archive(self, app, target):
        shutil.make_archive(str(target.with_suffix("")), "zip", app.parent, app.name)

    def unpack(self, archive, target):
        shutil.unpack_archive(archive, target)

    def preferences(self):
        return dict(self.prefs)


def bundle(path, source, version):
    (path / "Contents/MacOS").mkdir(parents=True)
    (path / swap.PLAYER).write_text(f"player {version}")
    (path / "Contents/Info.plist").write_bytes(plistlib.dumps(
        {"CFBundleIdentifier": swap.BUNDLE_ID, "CFBundleVersion": version, "OKPSourceSHA": source}))
    return path


class SwapCase(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="okp-swap-test-")
        self.addCleanup(temp.cleanup)
        for name in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            self.addCleanup(signal.signal, name, signal.getsignal(name))
        self.root = Path(temp.name)
        self.app = bundle(self.root / "Applications/OK Player.app", OLD, "10.1")
        self.new = bundle(self.root / "build/OK Player.app", NEW, "9.1000002")
        self.report = self.root / "report"
        self.report.mkdir()
        self.mac = FakeMac(self.root)

    def go(self, *extra, executable=None, agreed=True):
        return swap.main(["swap", str(self.new), "--source", NEW, "--work", str(self.root / "work"),
                          "--executable-sha256", executable or swap.digest(self.new / swap.PLAYER),
                          "--report", str(self.report), "--installed", str(self.app),
                          *(["--user-agreed"] if agreed else []), *extra], self.mac)

    def installed(self):
        return swap.info(self.app)["OKPSourceSHA"]

    def text(self, name):
        return (self.report / name).read_text()

    def assert_refused(self, why, **options):
        """Nothing is touched, and the answer comes at once."""
        self.assertEqual(self.go(**options), 3)
        self.assertEqual(self.installed(), OLD)
        self.assertEqual((self.mac.quit_calls, self.mac.opened), (0, []))
        self.assertIn(why, self.text("not-installed.md"))
        self.assertLessEqual(self.mac.now, swap.AGAIN)


class Moment(SwapCase):
    def test_a_closed_player_is_replaced_and_left_closed(self):
        self.assertEqual(self.go(agreed=False), 0)
        self.assertEqual(self.installed(), NEW)
        self.assertEqual(self.mac.opened, [])
        self.assertIn("left closed", self.text("installed.md"))
        self.assertLessEqual(self.mac.now, swap.AGAIN)

    def test_one_look_at_a_closed_player_is_not_enough(self):
        self.mac.events[swap.AGAIN] = lambda: self.mac.start(self.app)
        self.assert_refused("ask its user", agreed=False)

    def test_an_open_player_is_not_touched_without_its_users_agreement(self):
        self.mac.start(self.app)
        self.assert_refused("ask its user", agreed=False)

    def test_an_agreed_swap_starts_at_once_whatever_is_open(self):
        self.mac.start(self.app)
        self.mac.media = "media is open (Close media)"
        self.mac.asserted = 'pid 101(ok-player): x\npid 7(browser): NoIdleSleepAssertion named: "Playing audio"'
        quit_at, ask = [], self.mac.quit
        self.mac.quit = lambda pid: (quit_at.append(self.mac.now), ask(pid))
        self.assertEqual(self.go(), 0)
        self.assertEqual(quit_at, [0.0])
        self.assertEqual(self.mac.opened, [NEW])
        self.assertEqual(list(self.mac.running.values()), [NEW])

    def test_an_export_that_runs_is_not_cut_off(self):
        self.mac.start(self.app)
        self.mac.exports = True
        self.assert_refused("writing a clip")

    def test_an_export_that_starts_after_the_agreement_is_not_cut_off(self):
        self.mac.start(self.app)
        preferences = self.mac.preferences
        def during_the_backup():
            self.mac.exports = True
            return preferences()
        self.mac.preferences = during_the_backup
        self.assert_refused("writing a clip")
        self.assertEqual(list(self.mac.running.values()), [OLD])

    def updater_waits(self, source=None):
        """The player's own updater, with a build ready beside the app."""
        self.mac.start(self.app)
        self.mac.helpers.add(self.mac.next_pid)
        self.mac.updaters.add(self.mac.next_pid)
        if source:
            bundle(self.app.parent / ".okp-update-x1" / self.app.name, source, "9.9")

    def test_the_players_own_updater_with_the_same_build_installs_it_itself(self):
        self.mac.start(self.app)
        self.updater_waits(NEW)
        self.assert_refused("holds this build and installs it at the quit")
        self.assertEqual(list(self.mac.running.values()), [OLD, OLD])

    def test_the_players_own_updater_with_another_build_or_an_unreadable_one(self):
        for held, why in (("c" * 40, "another build, " + "c" * 40), (None, "cannot be read")):
            with self.subTest(why):
                self.setUp()
                self.mac.start(self.app)
                self.updater_waits(held)
                self.assert_refused(why)

    def test_an_updater_that_comes_after_the_agreement_stops_the_quit(self):
        self.mac.start(self.app)
        preferences = self.mac.preferences
        def during_the_backup():
            if not self.mac.updaters:
                self.updater_waits("c" * 40)
            return preferences()
        self.mac.preferences = during_the_backup
        self.assert_refused("another build")

    def test_a_player_under_test_is_not_touched(self):
        self.mac.start(self.app)
        self.mac.testing = True
        self.assert_refused("test settings")

    def test_a_running_copy_of_the_new_build_in_the_work_folder_blocks(self):
        copy = self.mac.copy
        def opened(source, target):
            copy(source, target)
            self.mac.start(target)
        self.mac.copy = opened
        self.assert_refused("copy of the new build runs")

    def test_the_menu_is_read_with_music_loaded_too(self):
        names = {title: swap.media_item(title) for title in ("Play", "Pause", "Play / Pause", "Playback", "Play Next")}
        self.assertEqual(names, {"Play": "Play / Pause", "Pause": "Play / Pause", "Play / Pause": "Play / Pause",
                                 "Playback": None, "Play Next": None})

    def test_two_processes_block(self):
        self.mac.start(self.app)
        self.mac.start(self.app)
        self.assert_refused("2 processes")

    def test_a_check_that_fails_means_not_now(self):
        self.mac.start(self.app)
        def fail(pid):
            raise swap.SwapError("ps failed")
        self.mac.has_test_settings = fail
        self.assert_refused("the check failed")

    def test_it_stops_when_something_else_was_installed_meanwhile(self):
        def update():
            shutil.rmtree(self.app)
            bundle(self.app, "c" * 40, "11.0")
        self.mac.events[swap.AGAIN] = update
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.installed(), "c" * 40)
        self.assertIn("replaced by something else", self.text("not-installed.md"))

    def test_check_changes_nothing(self):
        self.assertEqual(swap.main(["swap", "--check", "--installed", str(self.app)], self.mac), 0)
        self.assertEqual(self.installed(), OLD)


class Turn(SwapCase):
    def test_without_a_turn_nothing_is_replaced(self):
        self.assertEqual(self.go("--turn"), 3)
        self.assertEqual(self.installed(), OLD)
        self.assertIn("no turn", self.text("not-installed.md"))

    def test_a_turn_given_for_an_earlier_request_does_not_count(self):
        (self.report / "turn-held").write_text("9.1000002 an older request")
        self.assertEqual(self.go("--turn"), 3)
        self.assertEqual(self.installed(), OLD)
        self.assertIn("no turn", self.text("not-installed.md"))

    def test_the_turn_for_this_request_starts_the_swap(self):
        wanted = self.report / "turn-wanted"
        self.mac.events[20] = lambda: shutil.copy(wanted, self.report / "turn-held")
        self.assertEqual(self.go("--turn"), 0)
        self.assertEqual(self.installed(), NEW)
        self.assertFalse((self.report / "turn-held").exists())      # used up

    def test_two_requests_never_look_the_same(self):
        seen = []
        for _ in range(2):
            this = swap.Swap(self.mac, self.new, self.app, NEW, "", self.root / "work", self.report)
            write = this.write
            this.write = lambda name, text, write=write: (seen.append(text), write(name, text))
            self.assertFalse(this.has_turn())
        self.assertNotEqual(*seen)


class NewBuild(SwapCase):
    def refused(self, **kwargs):
        self.assertEqual(self.go(**kwargs), 1)
        self.assertEqual(self.installed(), OLD)
        self.assertIn("before anything was changed", self.text("not-installed.md"))
        self.assertEqual(list((self.root / "work").glob("**/*.app")), [])      # macOS could open it

    def test_an_invalid_signature_is_refused(self):
        self.mac.invalid.add(NEW)
        self.refused()

    def test_another_identity_is_refused(self):
        self.mac.identity[NEW] = "designated => someone else"
        self.refused()

    def test_another_executable_is_refused(self):
        self.refused(executable="0" * 64)

    def test_another_commit_is_refused(self):
        shutil.rmtree(self.new)
        bundle(self.new, "d" * 40, "9.1000002")
        self.refused()


class Failure(SwapCase):
    def setUp(self):
        super().setUp()
        self.mac.start(self.app)

    def after_exchange(self, act):
        """Do something right after the first exchange."""
        exchange, calls = self.mac.exchange, []
        def exchanged(one, other):
            exchange(one, other)
            calls.append(1)
            act(len(calls))
        self.mac.exchange = exchanged

    def assert_old_player_runs(self):
        self.assertEqual(self.installed(), OLD)
        self.assertEqual(list(self.mac.running.values()), [OLD])

    def test_a_player_that_does_not_quit_is_left_alone(self):
        self.mac.quits = False
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertEqual(self.mac.quit_calls, 1)
        self.assertIn("was not forced", self.text("needs-a-look.md"))      # it may still quit, unseen

    def test_a_player_that_quits_late_is_opened_again(self):
        self.mac.quits = False
        self.mac.events[40] = self.mac.running.clear
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()

    def test_a_backup_that_fails_after_the_quit_does_not_leave_the_player_closed(self):
        read = self.mac.preferences
        def preferences():
            if self.mac.quit_calls:
                raise OSError("disk full")
            return read()
        self.mac.preferences = preferences
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertIn("not touched", self.text("not-installed.md"))

    def test_a_player_opened_again_in_between_keeps_its_bundle(self):
        read, state = self.mac.preferences, {"done": False}
        def preferences():
            if self.mac.quit_calls and not state["done"]:
                state["done"] = True
                self.mac.start(self.app)
            return read()
        self.mac.preferences = preferences
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertEqual((self.mac.quit_calls, self.mac.opened), (1, []))       # it was left running

    def test_an_update_that_lands_during_the_quit_is_kept(self):
        def leave(pid):
            self.mac.running.pop(pid)
            shutil.rmtree(self.app)
            bundle(self.app, "c" * 40, "11.0")
        self.mac.quit = leave
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.installed(), "c" * 40)
        self.assertEqual(list(self.mac.running.values()), ["c" * 40])

    def test_a_new_version_that_does_not_start_is_rolled_back(self):
        self.mac.broken_start.add(NEW)
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertEqual(self.mac.opened, [NEW, OLD])
        self.assertIn("The old version is back, signature valid", self.text("not-installed.md"))

    def test_a_bundle_damaged_by_the_exchange_is_rolled_back(self):
        exchange, calls = self.mac.exchange, []
        def damaged(one, other):
            exchange(one, other)
            calls.append(1)
            if len(calls) == 1:
                (self.app / swap.PLAYER).write_text("damaged")
        self.mac.exchange = damaged
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertEqual(self.mac.opened, [OLD])

    def test_the_new_version_is_not_quit_while_somebody_uses_it(self):
        def used(app):
            self.mac.start(app)
            self.mac.media = "media is open (Pause)"
            raise swap.SwapError("open reported an error")
        self.mac.open = used
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.mac.quit_calls, 1)
        self.assertEqual(self.installed(), NEW)
        self.assertEqual(list(self.mac.running.values()), [NEW])
        self.assertIn("left alone: media is open", self.text("needs-a-look.md"))
        self.assertFalse((self.report / "not-installed.md").exists())

    def test_a_player_opened_in_the_moment_of_the_swap_gets_its_bundle_back(self):
        exchange, calls = self.mac.exchange, []
        def raced(one, other):
            calls.append(1)
            if len(calls) == 1:
                self.mac.start(self.app)
            exchange(one, other)
        self.mac.exchange = raced
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()
        self.assertEqual((self.mac.quit_calls, self.mac.opened), (1, []))
        self.assertEqual(self.mac.processes(self.app), list(self.mac.running))

    def test_an_error_right_after_the_exchange_is_still_seen_as_an_exchange(self):
        def interrupted(call):
            if call == 1:
                raise OSError("interrupted")
        self.after_exchange(interrupted)
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()

    def test_when_going_back_fails_the_old_version_is_opened_from_where_it_is(self):
        exchange, calls = self.mac.exchange, []
        def once(one, other):
            calls.append(1)
            if len(calls) > 1:
                raise OSError("busy")
            exchange(one, other)
            (self.app / swap.PLAYER).write_text("damaged")
        self.mac.exchange = once
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.mac.opened, [OLD])
        self.assertRegex(self.text("needs-a-look.md"), r"The player runs from `.*/stage/OK Player\.app`")
        self.assertIn("Going back failed: busy", self.text("needs-a-look.md"))

    def test_process_lists_that_fail_after_the_quit_do_not_leave_the_player_closed(self):
        real, failures = self.mac.processes, [1] * 5
        def flaky(app):
            if self.mac.quit_calls and failures:
                failures.pop()
                raise swap.SwapError("ps failed")
            return real(app)
        self.mac.processes = flaky
        self.assertEqual(self.go(), 0)
        self.assertEqual(list(self.mac.running.values()), [NEW])

    def test_an_installed_app_that_cannot_be_restored_is_not_replaced(self):
        self.mac.invalid.add(OLD)
        self.assertEqual(self.go(), 1)
        self.assert_old_player_runs()
        self.assertEqual(self.mac.quit_calls, 0)

    def test_ordinary_signals_work_again_after_an_attempt(self):
        before = signal.getsignal(signal.SIGTERM)
        self.mac.broken_start.add(NEW)
        self.assertEqual(self.go(), 3)
        self.assertEqual(signal.getsignal(signal.SIGTERM), before)


    def test_an_update_during_the_way_back_is_never_deleted(self):
        for moment in ("before", "during"):
            with self.subTest(moment):
                self.setUp()
                self.mac.broken_start.add(NEW)
                exchange, signed, calls = self.mac.exchange, self.mac.signed, []
                def update():
                    self.app.rename(self.root / "replaced.app")
                    bundle(self.app, "c" * 40, "11.0")
                def racing(one, other):
                    calls.append(1)
                    if len(calls) == 2 and moment == "during":
                        update()
                    exchange(one, other)
                self.mac.exchange = racing
                if moment == "before":
                    gone = swap.Swap.gone
                    def gone_then_update(this, seconds):
                        done = gone(this, seconds)
                        if self.installed() == NEW:
                            update()
                        return done
                    swap.Swap.gone = gone_then_update
                    self.addCleanup(setattr, swap.Swap, "gone", gone)
                self.assertEqual(self.go(), 3)
                there = [swap.info(app)["OKPSourceSHA"] for app in
                         [self.app, *(self.root / "work").glob("*/stage/OK Player.app")]]
                self.assertEqual(sorted(there), [OLD, "c" * 40])
                self.assertEqual(len(self.mac.running), 1)
                self.assertTrue((self.report / "needs-a-look.md").exists())
                if moment == "before":
                    self.assertEqual(self.installed(), "c" * 40)
                    swap.Swap.gone = gone

    def test_an_update_in_the_moment_of_the_first_exchange_is_kept_and_reported(self):
        exchange = self.mac.exchange
        def racing(one, other):
            self.app.rename(self.root / "replaced.app")
            bundle(self.app, "c" * 40, "11.0")
            exchange(one, other)
        self.mac.exchange = racing
        self.assertEqual(self.go(), 3)
        stage, = (self.root / "work").glob("*/stage/OK Player.app")
        self.assertEqual(swap.info(stage)["OKPSourceSHA"], "c" * 40)
        self.assertEqual(len(self.mac.running), 1)
        self.assertIn("nothing was deleted", self.text("needs-a-look.md"))

    def test_an_update_before_the_start_is_not_reported_as_this_build(self):
        def updated(app):
            self.app.rename(self.root / "replaced.app")
            bundle(self.app, "c" * 40, "11.0")
            FakeMac.open(self.mac, app)
        self.mac.open = updated
        self.assertEqual(self.go(), 3)
        self.assertFalse((self.report / "installed.md").exists())
        self.assertEqual(list(self.mac.running.values()), ["c" * 40])
        self.assertIn("something else was installed right after", self.text("needs-a-look.md"))

    def test_a_new_version_opened_during_the_way_back_keeps_its_files(self):
        self.mac.broken_start.add(NEW)
        exchange, calls = self.mac.exchange, []
        def raced(one, other):
            calls.append(1)
            if len(calls) == 2:
                self.mac.start(self.app)
            exchange(one, other)
        self.mac.exchange = raced
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.installed(), OLD)
        stage, = (self.root / "work").glob("*/stage/OK Player.app")
        self.assertEqual(swap.info(stage)["OKPSourceSHA"], NEW)
        self.assertIn("a player runs from it", self.text("not-installed.md"))

    def test_a_player_is_opened_even_when_processes_cannot_be_listed_any_more(self):
        def fail(folder):
            raise swap.SwapError("ps failed")
        self.after_exchange(lambda call: setattr(self.mac, "processes", fail))
        self.assertEqual(self.go(), 3)
        self.assertEqual(self.mac.opened, [OLD])           # the new version had not passed its checks yet
        self.assertIn("Opening the player again failed", self.text("needs-a-look.md"))

    def test_a_new_version_that_quits_late_is_still_rolled_back(self):
        def slow(app):
            FakeMac.open(self.mac, app)
            if self.installed() == NEW:
                self.mac.quits = False
                self.mac.events[self.mac.now + 60] = self.mac.running.clear
                raise swap.SwapError("open reported an error")
        self.mac.open = slow
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()

    def test_a_helper_is_not_taken_for_the_player(self):
        def helper(app):
            FakeMac.open(self.mac, app)
            if self.installed() == NEW:
                self.mac.helpers.add(self.mac.next_pid)
        self.mac.open = helper
        self.assertEqual(self.go(), 3)
        self.assert_old_player_runs()

    def test_a_player_that_quits_late_and_does_not_open_needs_a_look(self):
        self.mac.quits = False
        self.mac.broken_start.add(OLD)
        self.mac.events[40] = self.mac.running.clear
        self.assertEqual(self.go(), 3)
        self.assertIn("did not open again", self.text("needs-a-look.md"))


class RealMac(unittest.TestCase):
    """The reading of `ps`, with a pretended answer. This process stands for one that is alive."""

    def setUp(self):
        self.mac, self.me, self.paths, self.waits = swap.Mac(), os.getpid(), {}, []
        self.listing = f"  1 launchd\n{self.me} ok-player\n"
        self.mac.run = lambda *args, **options: swap.subprocess.CompletedProcess(args, 0, self.listing, "")
        self.mac.executable = self.paths.get
        self.mac.sleep = self.waits.append

    def processes(self):
        return self.mac.processes(Path("/Applications/OK Player.app"))

    def test_only_processes_of_this_bundle_count(self):
        self.paths[self.me] = "/Applications/OK Player.app/Contents/MacOS/ok-player"
        self.assertEqual(self.processes(), [self.me])
        self.paths[self.me] = "/Applications/OK Player.app copy/Contents/MacOS/ok-player"
        self.assertEqual(self.processes(), [])

    def test_an_unfinished_file_is_seen_in_the_player_and_in_what_it_started(self):
        mac = swap.Mac()
        with tempfile.TemporaryDirectory(prefix="okp-swap-test-") as folder:
            self.assertFalse(mac.writing(os.getpid()))
            for name in (".clip.ok-player-clip-a1.partial.mp4", ".film.mkv.ok-player-b2.partial"):
                with open(Path(folder) / name, "w"):
                    self.assertTrue(mac.writing(os.getpid()), name)
                child = subprocess.Popen([sys.executable, "-c", "input()", str(Path(folder) / name)],
                                         stdin=subprocess.PIPE)
                self.assertTrue(mac.writing(os.getpid()), name)
                child.communicate(b"\n")
            self.assertFalse(mac.writing(os.getpid()))

    def test_an_empty_process_list_is_an_error(self):
        self.listing = ""
        with self.assertRaises(swap.SwapError):
            self.processes()

    def test_a_player_whose_file_stays_unreadable_is_an_error(self):
        with self.assertRaises(swap.SwapError):
            self.processes()
        self.assertEqual(self.waits, [0.5])

    def test_a_player_that_is_just_quitting_gets_a_second_look(self):
        self.mac.sleep = lambda seconds: setattr(self, "listing", "  1 launchd\n")
        self.assertEqual(self.processes(), [])


class Report(SwapCase):
    def test_changes_in_the_users_files_are_named(self):
        self.mac.start(self.app)
        start = self.mac.open
        def opened(app):
            start(app)
            (self.mac.support / "history.json").write_text(json.dumps({"files": {"film": 1}}))
            (self.mac.support / "settings.json").unlink()
            self.mac.prefs["volume"] = 20
        self.mac.open = opened
        self.assertEqual(self.go(), 0)
        text = self.text("installed.md")
        for part in ("1 entries lost, 0 added", "settings.json is missing", "preferences changed: volume"):
            self.assertIn(part, text)

    def test_the_old_version_is_kept_as_a_zip_and_not_as_an_app(self):
        self.assertEqual(self.go(), 0)
        kept, = (self.root / "work").glob("*/OK-Player-10.1.zip")
        self.assertEqual(list((self.root / "work").glob("**/*.app")), [])
        shutil.unpack_archive(kept, self.root / "out")
        self.assertEqual(swap.info(self.root / "out/OK Player.app")["OKPSourceSHA"], OLD)

    def test_a_zip_that_fails_keeps_the_old_app_and_the_installation(self):
        def fail(app, target):
            raise OSError("disk full")
        self.mac.archive = fail
        self.assertEqual(self.go(), 0)
        self.assertEqual(self.installed(), NEW)
        self.assertEqual(len(list((self.root / "work").glob("*/stage/OK Player.app"))), 1)
        self.assertIn("still an app", self.text("installed.md"))

    def test_the_result_survives_a_report_folder_that_is_away(self):
        exchange = self.mac.exchange
        def away(one, other):
            exchange(one, other)
            self.report.rename(self.root / "away")
        self.mac.exchange = away
        self.assertEqual(self.go(), 0)
        self.assertEqual(len(list((self.root / "work").glob("*/installed.md"))), 1)

    def test_a_later_replacement_is_not_reported_as_this_build(self):
        archive = self.mac.archive
        def updated(app, target):
            archive(app, target)
            self.app.rename(self.root / "gone.app")
            bundle(self.app, "c" * 40, "11.0")
        self.mac.archive = updated
        self.assertEqual(self.go(), 0)
        self.assertIn("Replaced since then", self.text("installed.md"))

    def test_there_is_one_result_only(self):
        self.assertEqual(self.go(), 0)
        self.assertEqual([p.name for p in self.report.glob("*.md")], ["installed.md"])

    def test_backups_are_private(self):
        self.assertEqual(self.go(), 0)
        for folder in (self.root / "work").glob("*/state-*"):
            self.assertEqual(folder.stat().st_mode & 0o77, 0)

    def test_a_folder_that_holds_a_result_is_refused(self):
        self.assertEqual(self.go(), 0)
        self.assertEqual(self.go(), 1)


if __name__ == "__main__":
    unittest.main()
