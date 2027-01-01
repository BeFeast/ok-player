#!/usr/bin/env python3
"""Exercise the real signed updater and atomic AppImage pointer on Linux."""
import fcntl
import hashlib
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
import time
import unittest

UPDATER = Path(sys.argv.pop(1)).resolve()
SOURCE = "1" * 40
OLD_BUILD = 100
NEW_BUILD = 101


def encode(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def name(build):
    return f"OK-Player-0.11.0-beta.0.{build}-x86_64.AppImage"


class Feed(SimpleHTTPRequestHandler):
    """Static feed; `server.delay` slows the package body to model a long download."""

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path.endswith(".AppImage") and getattr(self.server, "delay", 0):
            time.sleep(self.server.delay)
        if self.path.endswith("/latest.json") and getattr(self.server, "manifest_delay", 0):
            time.sleep(self.server.manifest_delay)
        super().do_GET()


class SignedAppImage(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="okp-signed-updater-test-")
        cls.addClassCleanup(cls.temp.cleanup)
        cls.root = Path(cls.temp.name)
        cls.gpg_home = cls.root / "gpg"
        cls.gpg_home.mkdir(mode=0o700)
        cls.gpg = ("gpg", "--homedir", cls.gpg_home, "--batch", "--yes", "--pinentry-mode", "loopback",
                   "--passphrase", "")
        cls.addClassCleanup(subprocess.run, ["gpgconf", "--homedir", cls.gpg_home, "--kill", "all"])
        subprocess.run([*cls.gpg, "--quick-generate-key", "OK Player fixture <test@example.invalid>",
                        "rsa2048", "sign", "1d"], check=True, capture_output=True)
        fingerprints = subprocess.check_output([*cls.gpg, "--with-colons", "--fingerprint"], text=True)
        cls.fingerprint = next(line.split(":")[9] for line in fingerprints.splitlines() if line.startswith("fpr:"))
        cls.key = subprocess.check_output([*cls.gpg, "--export", cls.fingerprint])
        cls.player = cls.root / "player.c"
        cls.player.write_text("""
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
    const char *receipt = getenv("OKP_UPDATE_RESTART_RECEIPT");
    const char *reopened = getenv("OKP_UPDATE_RESTART_ERROR");
    const char *record = getenv("OKP_TEST_REOPEN_RECORD");
    if (record && (!receipt || PUBLISH_RECEIPT)) {
        // The test reads the record as soon as it is there, so it appears whole.
        char part[4096];
        snprintf(part, sizeof part, "%s.arguments", record);
        FILE *given = fopen(part, "w");
        if (!given) return 3;
        for (int i = 1; i < argc; i++) fprintf(given, "%s\\n", argv[i]);
        fclose(given);
        snprintf(part, sizeof part, "%s.part", record);
        FILE *out = fopen(part, "w");
        if (!out) return 3;
        fprintf(out, "%d\\n%s\\n", BUILD, reopened ? reopened : "");
        if (fclose(out) || rename(part, record)) return 3;
    }
    if (!receipt) return 0;
    if (!PUBLISH_RECEIPT) {
        // Another updater publishes its build while this one fails to start.
        const char *current = getenv("OKP_TEST_CURRENT"), *newer = getenv("OKP_TEST_NEWER");
        if (newer && (unlink(current) || symlink(newer, current))) return 4;
        return 1;
    }
    FILE *file = fopen(receipt, "wx");
    if (!file) return 2;
    fprintf(file, "%d\\n%s\\n", BUILD, SOURCE);
    return fclose(file);
}
""")

    def setUp(self):
        self.work = Path(tempfile.mkdtemp(prefix="test-", dir=self.root))
        self.target = self.work / "OK-Player.AppImage"
        self.pubkey = self.work / "fixture.gpg"
        self.pubkey.write_bytes(self.key)
        (self.work / "builds").mkdir(mode=0o700)
        self.previous = Path(f"builds/{OLD_BUILD}/{name(OLD_BUILD)}")
        self.image(OLD_BUILD, self.work / self.previous)
        self.target.symlink_to(self.previous)
        self.feed = self.work / "feed"
        self.feed.mkdir()
        handler = partial(Feed, directory=self.feed)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.worker = Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        self.addCleanup(self.worker.join)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def image(self, build, path, publish_startup=True):
        path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["cc", f"-DBUILD={build}", f'-DSOURCE="{SOURCE}"',
                        f"-DPUBLISH_RECEIPT={int(publish_startup)}", self.player, "-o", path],
                       check=True, capture_output=True)
        path.chmod(0o755)
        with path.open("r+b") as exe:
            exe.seek(8)
            exe.write(b"AI\x02")

    def release(self, *, bad_manifest=False, bad_package=False, publish_startup=True, channel="beta",
                build=NEW_BUILD):
        key = f"ok-player/linux/builds/{build}/{name(build)}"
        package = self.feed / key
        self.image(build, package, publish_startup)
        image = package.read_bytes()
        provenance = {"source": SOURCE, "build": build, "version": f"0.11.0-beta.0.{build}",
                      "filename": package.name, "sha256": sha(image), "size": len(image)}
        wire = encode(provenance)
        package.with_name("provenance.json").write_bytes(wire)
        manifest = self.feed / "ok-player/linux/beta/latest.json"
        signature_dir = manifest.parent / "manifests"
        signature_dir.mkdir(parents=True, exist_ok=True)
        release = {**provenance, "provenance_sha256": sha(wire), "schema": 1, "channel": channel,
                   "key": key, "fingerprint": self.fingerprint, "platform": "linux-appimage"}
        manifest.write_bytes(encode(release))
        self.sign(manifest, signature_dir / (sha(manifest.read_bytes()) + ".sig"), bad_manifest)
        self.sign(package, package.with_suffix(".AppImage.sig"), bad_package)
        return release

    def sign(self, path, sig, corrupt):
        subprocess.run([*self.gpg, "--output", sig, "--detach-sign", path], check=True, capture_output=True)
        if corrupt:
            data = bytearray(sig.read_bytes())
            data[-1] ^= 1
            sig.write_bytes(data)

    def command(self, action, *extra):
        return [UPDATER, f"fixture-{action}", "beta", str(OLD_BUILD), SOURCE, self.target,
                str(self.server.server_port), self.pubkey, *extra]

    def apply(self, release):
        with subprocess.Popen(["sleep", "60"]) as player:
            try:
                with subprocess.Popen(self.command("install", release["sha256"], str(player.pid)),
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                      text=True) as helper:
                    line = helper.stdout.readline()
                    if line == "ready\n":
                        stages = list(self.work.glob(".okp-update-*"))
                        self.assertEqual(len(stages), 1)
                        self.assertEqual(stages[0].stat().st_mode & 0o777, 0o700)
                        helper.stdin.write("relaunch\n")
                        helper.stdin.flush()
                        player.terminate()
                        player.wait(timeout=5)
                    _, error = helper.communicate(timeout=35)
                    return helper.returncode, line, error
            finally:
                if player.poll() is None:
                    player.terminate()

    def stage(self, release, reopen_record=None, **extra):
        """Start a player and an updater, and wait until the updater holds the stage."""
        player = subprocess.Popen(["sleep", "60"])
        self.addCleanup(lambda: player.poll() is None and player.kill())
        env = {**os.environ, **extra}
        if reopen_record:
            env["OKP_TEST_REOPEN_RECORD"] = str(reopen_record)
        helper = subprocess.Popen(self.command("install", release["sha256"], str(player.pid)), env=env,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(lambda: helper.poll() is None and helper.kill())
        return player, helper

    def stages(self):
        return list(self.work.glob(".okp-update-*"))

    def assert_untouched(self, helper, *, within=5):
        status = helper.wait(timeout=within)
        self.assertEqual(status, 0, helper.stderr.read())
        self.assertEqual(self.stages(), [])
        self.assertEqual(self.target.readlink(), self.previous)

    def test_confirmed_release_is_installed_after_the_player_quits(self):
        release = self.release()
        player, helper = self.stage(release)
        self.assertEqual(helper.stdout.readline(), "ready\n")
        helper.stdin.write("confirm\n")
        helper.stdin.flush()
        self.assertEqual(helper.stdout.readline(), "confirmed\n")
        helper.stdin.write("commit\n")
        helper.stdin.close()
        player.terminate()
        player.wait(timeout=5)
        self.assertEqual(helper.wait(timeout=35), 0, helper.stderr.read())
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

    def install_while_open(self, build, publish_startup=True):
        """Another window or a local install moves the managed link under an open player."""
        link = Path(f"builds/{build}/{name(build)}")
        self.image(build, self.work / link, publish_startup)
        self.target.unlink()
        self.target.symlink_to(link)
        return link

    def restart(self, release, record, commit="commit"):
        """What Install & Relaunch does in the player, up to the end of the updater."""
        player, helper = self.stage(release, reopen_record=record)
        self.assertEqual(helper.stdout.readline(), "ready\n", "the updater refused")
        helper.stdin.write("confirm\n")
        helper.stdin.flush()
        self.assertEqual(helper.stdout.readline(), "confirmed\n")
        helper.stdin.write(commit + "\n")
        helper.stdin.close()
        self.assertFalse(record.exists(), "a second player opened before the first quit")
        player.terminate()
        player.wait(timeout=5)
        self.assertEqual(helper.wait(timeout=35), 0, helper.stderr.read())
        self.assertEqual(self.stages(), [])

    def opened(self, record):
        deadline = time.monotonic() + 10
        while not record.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertTrue(record.exists(), "no player was opened")
        build, _, error = record.read_text().partition("\n")
        return int(build), error.strip()

    def test_a_playing_film_is_named_only_to_a_build_that_knows_the_argument(self):
        pressed = "1800000000"
        for build, commit, given in ((1202, f"commit playing {pressed}", ""), (1203, "commit", ""),
                                     (1204, "commit playing now", ""),
                                     (1205, f"commit playing {pressed}", f"--play-on={pressed}\n")):
            with self.subTest(build=build, commit=commit):
                self.target.unlink()
                self.target.symlink_to(self.previous)
                record = self.work / f"opened-{build}"
                self.restart(self.release(build=build), record, commit)
                self.assertEqual(self.opened(record), (build, ""))
                self.assertEqual(record.with_name(record.name + ".arguments").read_text(), given)

    def test_a_build_installed_while_the_player_was_open_is_opened_without_a_download(self):
        for installed in (NEW_BUILD, NEW_BUILD + 1):
            with self.subTest(installed=installed):
                release = self.release()
                (self.feed / release["key"]).unlink()  # a download would fail
                link = self.install_while_open(installed)
                before = sha(self.target.read_bytes())
                record = self.work / f"opened-{installed}"
                self.restart(release, record)
                self.assertEqual(self.opened(record), (installed, ""))
                self.assertEqual(self.target.readlink(), link)
                self.assertEqual(sha(self.target.read_bytes()), before)
                for path in (self.feed / "ok-player").glob("linux/beta/manifests/*.sig"):
                    path.unlink()

    def confirmed_then_quit(self, release, record, before_quit=lambda: None, **extra):
        player, helper = self.stage(release, reopen_record=record, **extra)
        self.assertEqual(helper.stdout.readline(), "ready\n", "the updater refused")
        before_quit()
        helper.stdin.write("relaunch\n")
        helper.stdin.close()
        helper.stderr.close()  # the player that read it is gone
        player.terminate()
        player.wait(timeout=5)
        self.assertNotEqual(helper.wait(timeout=35), 0)
        self.assertEqual(self.stages(), [])

    def test_a_build_installed_meanwhile_that_does_not_start_brings_the_open_one_back(self):
        release = self.release()
        link = self.install_while_open(NEW_BUILD, publish_startup=False)
        record = self.work / "opened"
        self.confirmed_then_quit(release, record)
        build, error = self.opened(record)
        self.assertEqual(build, OLD_BUILD)
        self.assertIn("exited before confirming startup", error)
        # The icon on the desktop opens the one that works as well.
        self.assertNotEqual(link, self.previous)
        self.assertEqual(self.target.readlink(), self.previous)

    def damage(self, link):
        """The image is no longer the one that was installed, in the same file."""
        image = self.work / link
        image.with_name("release.json").write_text(json.dumps({"sha256": sha(image.read_bytes())}))
        with image.open("ab") as out:
            out.write(b"more")

    def test_a_build_damaged_before_the_restart_leaves_the_open_one(self):
        for staged in (True, False):
            with self.subTest(installed_before_staging=staged):
                self.setUp()
                release = self.release()
                record = self.work / "opened"
                link = self.install_while_open(NEW_BUILD) if staged else None
                self.confirmed_then_quit(
                    release, record, lambda: self.damage(link or self.install_while_open(NEW_BUILD + 1)))
                build, error = self.opened(record)
                self.assertEqual(build, OLD_BUILD)
                self.assertNotEqual(error, "")
                self.assertEqual(self.target.readlink(), self.previous)

    def test_a_build_published_while_another_fails_to_start_is_kept(self):
        release = self.release()
        newer = self.install_while_open(NEW_BUILD + 1)
        self.install_while_open(NEW_BUILD, publish_startup=False)
        record = self.work / "opened"
        self.confirmed_then_quit(release, record, OKP_TEST_CURRENT=str(self.target), OKP_TEST_NEWER=str(newer))
        self.assertEqual(self.opened(record)[0], NEW_BUILD + 1)
        self.assertEqual(self.target.readlink(), newer)

    def test_a_player_damaged_during_an_update_that_does_not_start_opens_the_newest_whole_build(self):
        whole = Path(f"builds/{OLD_BUILD - 1}/{name(OLD_BUILD - 1)}")
        for build in (OLD_BUILD - 2, OLD_BUILD - 1):
            self.image(build, self.work / f"builds/{build}/{name(build)}")
        record = self.work / "opened"
        self.confirmed_then_quit(self.release(publish_startup=False), record, lambda: self.damage(self.previous))
        self.assertEqual(self.opened(record)[0], OLD_BUILD - 1)
        self.assertEqual(self.target.readlink(), whole)

    def desktop(self, **results):
        """The programs that show a notification: what each was given is kept, and how each ends."""
        tools = self.work / "tools"
        tools.mkdir()
        for tool, status in results.items():
            path = tools / tool.replace("_", "-")
            path.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" > "{self.work}/said-{path.name}"\nexit {status}\n')
            path.chmod(0o755)
        return f"{tools}:{os.environ['PATH']}"

    def test_when_no_whole_build_is_left_the_desktop_says_what_to_download(self):
        path = self.desktop(notify_send=1, gdbus=0)
        record = self.work / "opened"
        self.confirmed_then_quit(self.release(publish_startup=False), record, lambda: self.damage(self.previous),
                                 PATH=path)
        self.assertFalse(record.exists())
        for tool in ("notify-send", "gdbus"):  # the second one when the first does not show it
            self.assertIn("Download OK Player again", (self.work / f"said-{tool}").read_text())

    def test_when_the_last_build_does_not_open_the_desktop_says_what_to_download(self):
        path = self.desktop(notify_send=0, gdbus=0)
        lock = self.work / ".appimage.lock"

        def close_lock():
            lock.unlink(missing_ok=True)
            lock.symlink_to("missing/lock")  # nobody can open it, root neither

        record = self.work / "opened"
        self.confirmed_then_quit(self.release(), record, close_lock, PATH=path)
        self.assertFalse(record.exists())
        self.assertIn("Download OK Player again", (self.work / "said-notify-send").read_text())
        self.assertFalse((self.work / "said-gdbus").exists())

    def hold_lock(self, program, mode=fcntl.LOCK_SH):
        """A process of its own that has the lock, the way the first launchers let it be inherited."""
        path = self.work / program
        path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["cc", "-x", "c", "-", "-o", path], input=b"#include <unistd.h>\nint main(void) { pause(); }\n",
                       check=True, capture_output=True)
        with (self.work / ".appimage.lock").open("a") as lock:
            fcntl.flock(lock, mode)
            holder = subprocess.Popen([path], pass_fds=[lock.fileno()])
        self.addCleanup(holder.wait)
        self.addCleanup(holder.kill)
        return holder

    def test_what_an_earlier_player_left_behind_does_not_stop_an_update(self):
        runtime = self.hold_lock(f"builds/{OLD_BUILD}/OK-Player-runtime.AppImage")
        browser = self.hold_lock("browser")
        status, phase, error = self.apply(self.release())
        self.assertEqual((status, phase), (0, "ready\n"), error)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))
        self.assertIsNone(runtime.poll())  # it is left alone
        self.assertIsNone(browser.poll())

    def test_a_second_open_player_or_installer_stops_an_update_and_says_what_to_close(self):
        for holders in ((("leftover", fcntl.LOCK_SH), ("tools/flock", fcntl.LOCK_SH)),
                        (("installer", fcntl.LOCK_EX),)):
            with self.subTest(holders=holders):
                release = self.release()
                open_now = [self.hold_lock(*holder) for holder in holders]
                try:
                    status, phase, error = self.apply(release)
                finally:
                    for process in open_now:
                        process.kill()
                        process.wait()
                self.assertNotEqual(status, 0)
                self.assertEqual(phase, "ready\n")
                self.assertIn("Close the other OK Player or restart the computer", error)
                self.assertEqual(self.target.readlink(), self.previous)

    def test_a_build_taken_back_before_the_restart_is_not_reported_as_the_update(self):
        release = self.release()
        self.install_while_open(NEW_BUILD)
        record = self.work / "opened"

        def take_back():
            self.target.unlink()
            self.target.symlink_to(self.previous)

        self.confirmed_then_quit(release, record, take_back)
        build, error = self.opened(record)
        self.assertEqual(build, OLD_BUILD)
        self.assertIn("A newer build is installed. Close OK Player", error)

    def test_an_offer_newer_than_the_build_installed_meanwhile_is_installed(self):
        release = self.release(build=NEW_BUILD + 1)
        self.install_while_open(NEW_BUILD)
        self.restart(release, self.work / "opened")
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD + 1}/{name(NEW_BUILD + 1)}"))

    def test_a_failed_start_goes_back_to_the_build_installed_meanwhile(self):
        release = self.release(build=NEW_BUILD + 1, publish_startup=False)
        link = self.install_while_open(NEW_BUILD)
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "ready\n")
        self.assertIn("exited before confirming startup", error)
        self.assertEqual(self.target.readlink(), link)

    def test_a_build_installed_after_staging_is_opened_and_not_replaced(self):
        release = self.release()
        record = self.work / "opened"
        self.confirmed_then_quit(release, record, lambda: self.install_while_open(NEW_BUILD + 1))
        link = Path(f"builds/{NEW_BUILD + 1}/{name(NEW_BUILD + 1)}")
        build, error = self.opened(record)
        self.assertEqual(build, NEW_BUILD + 1)
        self.assertIn("A newer build is installed. Close OK Player", error)
        self.assertEqual(self.target.readlink(), link)

    def test_a_link_that_leaves_the_builds_is_refused(self):
        release = self.release()
        stray = self.work / "elsewhere" / name(NEW_BUILD)
        self.image(NEW_BUILD, stray)
        self.target.unlink()
        self.target.symlink_to(Path("elsewhere") / name(NEW_BUILD))
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "")
        self.assertIn("This copy cannot update itself", error)

    def test_a_damaged_build_is_not_updated_over(self):
        release = self.release()
        note = (self.work / self.previous).with_name("release.json")
        note.write_text(json.dumps({"sha256": sha((self.work / self.previous).read_bytes())}))
        with (self.work / self.previous).open("ab") as image:
            image.write(b"more")
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "")
        self.assertIn("This copy cannot update itself", error)
        self.assertIn("Download OK Player and install it again", error)
        self.assertEqual(self.target.readlink(), self.previous)

    def test_release_replaced_after_staging_is_not_installed(self):
        release = self.release()
        player, helper = self.stage(release)
        self.assertEqual(helper.stdout.readline(), "ready\n")
        self.release(build=NEW_BUILD + 1)
        helper.stdin.write("confirm\n")
        helper.stdin.flush()
        self.assertEqual(helper.stdout.readline(), "superseded\n")
        self.assert_untouched(helper)
        self.assertIsNone(player.poll())

    def test_legacy_relaunch_is_revalidated_and_reopens_the_unchanged_app(self):
        # A first-generation shell sends `relaunch`, stops listening and quits at once.
        for change in ("withdraw", "replace", "republish", "offline"):
            with self.subTest(change=change):
                record = self.work / f"reopened-{change}"
                release = self.release()
                player, helper = self.stage(release, reopen_record=record)
                self.assertEqual(helper.stdout.readline(), "ready\n")
                manifest = self.feed / "ok-player/linux/beta/latest.json"
                if change == "withdraw":
                    manifest.unlink()
                    self.release(build=OLD_BUILD)
                elif change == "replace":
                    self.release(build=NEW_BUILD + 1)
                elif change == "republish":
                    # Same build number, different signed artifact.
                    manifest.unlink()
                    self.release(publish_startup=False)
                else:
                    manifest.unlink()
                helper.stdin.write("relaunch\n")
                helper.stdin.close()
                helper.stdout.close()
                player.terminate()
                player.wait(timeout=5)
                self.assertNotEqual(helper.wait(timeout=60), 0)
                self.assertEqual(self.stages(), [])
                self.assertEqual(self.target.readlink(), self.previous)
                deadline = time.monotonic() + 10
                while not record.exists() and time.monotonic() < deadline:
                    time.sleep(0.05)
                build, _, error = record.read_text().partition("\n")
                self.assertEqual(build, str(OLD_BUILD))
                self.assertTrue(error.strip(), "the reopened app got no reason")
                for path in (self.feed / "ok-player").glob("linux/beta/manifests/*.sig"):
                    path.unlink()
                manifest.unlink(missing_ok=True)

    def test_player_leaving_while_the_channel_is_rechecked_installs_nothing(self):
        # Restart Now sent `confirm`, then the player quit or crashed before it
        # read `confirmed` and sent `commit`.
        release = self.release()
        player, helper = self.stage(release)
        self.assertEqual(helper.stdout.readline(), "ready\n")
        # The re-check hangs; the player (or its confirmation timeout) gives up.
        self.server.manifest_delay = 20
        self.server.block_on_close = False
        helper.stdin.write("confirm\n")
        helper.stdin.flush()
        time.sleep(0.5)
        self.assertEqual(len(self.stages()), 1)
        started = time.monotonic()
        helper.stdin.close()
        player.terminate()
        player.wait(timeout=5)
        # The stage goes at once, without waiting for the stalled check.
        self.assert_untouched(helper, within=5)
        self.assertLess(time.monotonic() - started, 5)

    def test_failed_recheck_keeps_the_stage_and_waits_for_another_request(self):
        release = self.release()
        player, helper = self.stage(release)
        self.assertEqual(helper.stdout.readline(), "ready\n")
        (self.feed / "ok-player/linux/beta/latest.json").unlink()
        helper.stdin.write("confirm\n")
        helper.stdin.flush()
        self.assertTrue(helper.stdout.readline().startswith("retry "))
        self.assertEqual(len(self.stages()), 1)
        self.assertIsNone(helper.poll())
        helper.stdin.close()
        self.assert_untouched(helper)

    def test_player_quitting_after_staging_leaves_the_app_untouched(self):
        release = self.release()
        player, helper = self.stage(release)
        self.assertEqual(helper.stdout.readline(), "ready\n")
        self.assertEqual(len(self.stages()), 1)
        helper.stdin.close()
        player.terminate()
        self.assert_untouched(helper)

    def test_player_quitting_during_the_download_cancels_it_promptly(self):
        release = self.release()
        self.server.delay = 20
        self.server.block_on_close = False  # do not wait for the stalled transfer in cleanup
        _, helper = self.stage(release)
        deadline = time.monotonic() + 10
        while not self.stages() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertEqual(len(self.stages()), 1)
        started = time.monotonic()
        helper.stdin.close()
        self.assert_untouched(helper, within=5)
        self.assertLess(time.monotonic() - started, 5)

    def test_checked_verified_and_restarted(self):
        release = self.release()
        result = subprocess.run(self.command("check"), capture_output=True, text=True, check=True)
        self.assertEqual(json.loads(result.stdout), release)
        status, phase, error = self.apply(release)
        self.assertEqual((status, phase), (0, "ready\n"), error)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))
        self.assertEqual(sha(self.target.read_bytes()), release["sha256"])
        self.assertEqual(json.loads((self.target.resolve().parent / "release.json").read_text()), release)
        self.assertTrue((self.work / self.previous).is_file())

    def test_invalid_manifest_stops_check(self):
        self.release(bad_manifest=True)
        result = subprocess.run(self.command("check"), capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("signature could not be verified", result.stderr)
        self.assertEqual(self.target.readlink(), self.previous)

    def test_signed_manifest_from_other_channel_is_rejected(self):
        self.release(channel="stable")
        result = subprocess.run(self.command("check"), capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("invalid release identity", result.stderr)

    def test_current_build_is_not_offered_again(self):
        self.release()
        argv = self.command("check")
        argv[3] = str(NEW_BUILD)
        result = subprocess.run(argv, capture_output=True, text=True, check=True)
        self.assertIsNone(json.loads(result.stdout))

    def test_the_number_of_this_build_with_other_source_is_not_offered_or_installed(self):
        release = self.release()
        for action, extra in (("check", ()), ("install", (release["sha256"], str(os.getppid())))):
            argv = self.command(action, *extra)
            argv[3], argv[4] = str(NEW_BUILD), "2" * 40
            # The input stays open, as a player holds it: closing it would end the install first.
            with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True) as helper:
                self.assertNotEqual(helper.wait(timeout=30), 0)
                offered, refusal = helper.stdout.read(), helper.stderr.read()
            self.assertEqual(offered, "")
            # The player knows this case by these words and shows no failed check.
            self.assertEqual(refusal.strip().splitlines()[-1],
                             "The release has this build number but a different source revision.")
        self.assertEqual(self.target.readlink(), self.previous)

    def test_invalid_package_stops_before_restart(self):
        release = self.release(bad_package=True)
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "")
        self.assertIn("signature could not be verified", error)
        self.assertEqual(self.target.readlink(), self.previous)

    def test_wrong_package_digest_stops_before_restart(self):
        release = self.release()
        package = self.feed / release["key"]
        payload = bytearray(package.read_bytes())
        payload[-1] ^= 1
        package.write_bytes(payload)
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "")
        self.assertIn("wrong SHA-256", error)
        self.assertEqual(self.target.readlink(), self.previous)

    def test_failed_startup_rolls_back(self):
        release = self.release(publish_startup=False)
        status, phase, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertEqual(phase, "ready\n")
        self.assertIn("exited before confirming startup", error)
        self.assertEqual(self.target.readlink(), self.previous)


if __name__ == "__main__":
    unittest.main(verbosity=2)
