#!/usr/bin/env python3
"""Exercise the real signed updater and atomic AppImage pointer on Linux."""
import contextlib
from contextlib import contextmanager
import fcntl
import hashlib
import resource
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import re
import signal
import os
from pathlib import Path
import subprocess
import sys
import shutil
import tempfile
from threading import Thread
import time
import unittest

UPDATER = Path(sys.argv.pop(1)).resolve()
ROOT = Path(__file__).resolve().parents[2]
LAUNCHER = ROOT / "scripts/launch-linux-appimage.sh"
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


class Fixture(unittest.TestCase):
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
#include <signal.h>
#include <fcntl.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <string.h>
#include <unistd.h>

// A player has a lock of its own. While an updater tries it, that has the lock, and this waits.
static void take_the_lock(void) {
    char file[4096];
    ssize_t size = readlink("/proc/self/exe", file, sizeof file - 32);
    for (int up = 0; up < 3; up++) while (size > 0 && file[--size] != '/');
    strcpy(file + size, "/.appimage.lock");
    int own = open(file, O_RDONLY | O_CLOEXEC);
    if (own < 0 || flock(own, LOCK_SH)) exit(6);
}

int main(int count, char **arguments) {
    if (count == 3 && !strcmp(arguments[1], "--mounts")) {
        // The process of the AppImage runtime that has mounted it: it serves the files, whoever still lives.
        open(arguments[2], O_RDWR);
        sleep(60);
        return 0;
    }
    if (count == 2 && !strcmp(arguments[1], "--self-check")) {
        const char *home = getenv("HOME");
        if (getenv("DISPLAY") || getenv("WAYLAND_DISPLAY") || !home || !strstr(home, "/.okp-update-")) return 4;
        FILE *starts = fopen(getenv("OKP_TEST_STARTS"), "a");
        if (!starts) return 5;
        if (getenv("OKP_TEST_BUSY")) {
            // It and a child of it, which does not mind being asked.
            pid_t child = fork();
            if (!child) { signal(SIGTERM, SIG_IGN); sleep(60); return 0; }
            fprintf(starts, "%d %d\\n", getpid(), child);
            fclose(starts);
            sleep(60);
        } else {
            fprintf(starts, "%d\\n", getpid());
            fclose(starts);
        }
        if (getenv("OKP_TEST_KILLED")) raise(SIGKILL);
        if (FIRST_START == 1) abort();
        if (FIRST_START == 2) return 1;
        if (FIRST_START == 3) return 0;
        printf("%d\\n%s\\n", BUILD, SOURCE);
        return 0;
    }
    const char *opened = getenv("OKP_TEST_OPENED");
    if (opened) {
        FILE *list = fopen(opened, "a");
        if (!list) return 5;
        fprintf(list, "%d", BUILD);
        for (int at = 1; at < count; at++) fprintf(list, "|%s", arguments[at]);
        fprintf(list, "\\n");
        fclose(list);
    }
    // The runtime has started this process before the player, so it has all that the player was given.
    const char *leaves = getenv("OKP_TEST_LEAVES");
    if (leaves && !fork()) {
        open(leaves, O_RDWR | O_CREAT, 0600);
        setsid();
        sleep(20);
        return 0;
    }
    const char *how = BUILD > OLD_BUILD ? getenv("OKP_TEST_REAL_START") : 0;
    const char *blocked = getenv("OKP_TEST_BLOCKS");
    if (how && blocked) { unlink(blocked); mkdir(blocked, 0700); }
    if (how && !strcmp(how, "slow")) sleep(2);
    if (how && !strcmp(how, "hangs")) sleep(60);
    if (how && !strcmp(how, "ends late")) { sleep(4); return 0; }
    if (how && !strcmp(how, "ends")) return 0;
    if (how && (!strcmp(how, "forwards") || !strcmp(how, "no display"))) {
        // The words of okp_core::signed_update_state::first_window.
        FILE *file = fopen(getenv("OKP_UPDATE_RESTART_RECEIPT"), "w");
        if (!file) return 2;
        fputs(*how == 'f' ? "handed over\\n" : "no display\\n", file);
        fclose(file);
        return *how != 'f';
    }
    if (how && !strcmp(how, "is ended")) raise(SIGKILL);
    const char *receipt = getenv("OKP_UPDATE_RESTART_RECEIPT");
    const char *reopened = getenv("OKP_UPDATE_RESTART_ERROR");
    const char *record = getenv("OKP_TEST_REOPEN_RECORD");
    if (reopened && record) {
        // The test reads the record as soon as it is there, so it appears whole.
        char part[4096];
        snprintf(part, sizeof part, "%s.part", record);
        FILE *out = fopen(part, "w");
        if (!out) return 3;
        fprintf(out, "%d\\n%s\\n", BUILD, reopened);
        if (fclose(out) || rename(part, record)) return 3;
    }
    if (!receipt) return 0;
    if (!PUBLISH_RECEIPT) return 1;
    FILE *file = fopen(receipt, "wx");
    if (!file) return 2;
    fprintf(file, "%d\\n%s\\n", BUILD, SOURCE);
    if (fclose(file)) return 2;
    take_the_lock();
    if (how && !strcmp(how, "slow")) sleep(3);
    const char *status = getenv("OKP_TEST_STATUS");
    return status ? atoi(status) : 0;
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
        self.home = self.work / "home"
        self.install_launcher()
        self.feed = self.work / "feed"
        self.feed.mkdir()
        handler = partial(Feed, directory=self.feed)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.worker = Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        self.addCleanup(self.worker.join)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def image(self, build, path, publish_startup=True, first_start=0):
        path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["cc", f"-DBUILD={build}", f'-DSOURCE="{SOURCE}"',
                        f"-DPUBLISH_RECEIPT={int(publish_startup)}",
                        f"-DFIRST_START={first_start}", f"-DOLD_BUILD={OLD_BUILD}", self.player, "-o", path],
                       check=True, capture_output=True)
        path.chmod(0o755)
        with path.open("r+b") as exe:
            exe.seek(8)
            exe.write(b"AI\x02")

    def release(self, *, bad_manifest=False, bad_package=False, publish_startup=True, channel="beta",
                build=NEW_BUILD, first_start=0):
        key = f"ok-player/linux/builds/{build}/{name(build)}"
        package = self.feed / key
        self.image(build, package, publish_startup, first_start)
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

    running = OLD_BUILD

    def command(self, action, *extra, running=None):
        running = running or self.running
        return [UPDATER, f"fixture-{action}", "beta", str(running), SOURCE, self.target,
                str(self.server.server_port), self.pubkey, *extra]

    def apply(self, release, meanwhile=None, staged=None, **more):
        with subprocess.Popen(["sleep", "60"]) as player:
            try:
                with subprocess.Popen(self.command("install", release["sha256"], str(player.pid)),
                                      env={**os.environ, "OKP_TEST_OPENED": str(self.work / "opened"), **more},
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                      text=True) as helper:
                    line = helper.stdout.readline()
                    if line == "ready\n":
                        stages = list(self.work.glob(".okp-update-*"))
                        self.assertEqual(len(stages), 1)
                        self.assertEqual(stages[0].stat().st_mode & 0o777, 0o700)
                        if staged:
                            staged(stages[0])
                        helper.stdin.write("relaunch\n")
                        helper.stdin.flush()
                        player.terminate()
                        player.wait(timeout=5)
                    if meanwhile:
                        meanwhile()
                    _, error = helper.communicate(timeout=35)
                    return helper.returncode, line, error
            finally:
                if player.poll() is None:
                    player.terminate()

    def stage(self, release, reopen_record=None):
        """Start a player and an updater, and wait until the updater holds the stage."""
        player = subprocess.Popen(["sleep", "60"])
        self.addCleanup(lambda: player.poll() is None and player.kill())
        env = dict(os.environ)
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
        helper.said = helper.stderr.read()
        self.assertEqual(status, 0, helper.said)
        self.assertEqual(self.stages(), [])
        self.assertEqual(self.target.readlink(), self.previous)

    def keep(self, release, running=None, **options):
        """Download `release` for the close of a player, as an open player asks for it."""
        with subprocess.Popen(self.command("keep", release["sha256"], str(os.getpid()), running=running),
                              **{"env": self.first_start(), **options},
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              text=True) as helper:
            line = helper.stdout.readline()
            return helper.wait(timeout=35), line, helper.stderr.read()

    def first_start(self, **more):
        """The environment for a helper that starts a downloaded build."""
        return {**os.environ, "DISPLAY": ":99", "OKP_TEST_STARTS": str(self.work / "starts"), **more}

    def starts(self):
        """The processes of each first start so far."""
        path = self.work / "starts"
        return [[int(pid) for pid in line.split()] for line in path.read_text().splitlines()] if path.exists() else []

    def assert_gone(self, processes):
        def runs(pid):
            try:
                state = Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()[0]
            except (FileNotFoundError, ProcessLookupError):
                return False
            # In a container nobody may collect an orphan that has ended.
            return state != "Z"

        deadline = time.monotonic() + 5
        while any(map(runs, processes)) and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertEqual([pid for pid in processes if runs(pid)], [])

    @contextmanager
    def telling_of(self, helper):
        """When this fails, it says what `helper` has said, and how that and what it has started are."""
        began = time.monotonic()
        try:
            yield
        except Exception as error:
            starts = self.starts()
            said = [f"after {time.monotonic() - began:.1f} s, load {os.getloadavg()[0]:.1f}", f"starts: {starts}",
                    f"folder: {sorted(path.name for path in self.work.iterdir())}"]
            for pid in {helper.pid, *(pid for line in starts for pid in line)}:
                try:
                    said.append(f"/proc/{pid}/stat: {Path(f'/proc/{pid}/stat').read_text().strip()}")
                except OSError as gone:
                    said.append(f"/proc/{pid}: {gone.strerror}")
            said.append(f"helper: {helper.poll()}")
            if helper.returncode is None:
                helper.kill()
            said.append(f"its stderr: {getattr(helper, 'said', None) or helper.stderr.read()!r}")
            raise AssertionError("\n".join([f"{type(error).__name__}: {error}", *said])) from error

    def assert_candidate(self, build, link=None):
        """`build` has gone in, and the link stays where it was until that has opened."""
        self.assertEqual(self.target.readlink(), link or self.previous)
        self.assertEqual(json.loads((self.work / "first-start/note.json").read_text())["build"], build)
        self.assertTrue((self.work / f"builds/{build}/{name(build)}").is_file())
        self.assertFalse((self.work / f"waiting/{build}").exists())

    def goes_in(self, release, limit="20000"):
        """`release` waits, and the only player closes: it is the candidate now."""
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        player = self.open_player()
        helper = self.close(release, player, OKP_TEST_FIRST_WINDOW_MS=limit)
        self.quit(player)
        self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
        self.assert_candidate(release["build"])

    def launch(self, *arguments, wait=True, **more):
        """The viewer opens the player with the launcher that is installed."""
        environment = {**os.environ, "OKP_TEST_OPENED": str(self.work / "opened"),
                       "OKP_TEST_REOPEN_RECORD": str(self.work / "said"), **more}
        launcher = subprocess.Popen([self.launcher(environment), *arguments], env=environment,
                                    stdin=subprocess.DEVNULL, start_new_session=True)
        self.addCleanup(lambda: launcher.poll() is None and launcher.kill())
        return launcher.wait(timeout=40) if wait else launcher

    def install_launcher(self):
        path = self.home / ".local/bin/ok-player"
        path.parent.mkdir(parents=True)
        shutil.copy(LAUNCHER, path)

    def launcher(self, environment):
        """The one of scripts/install-linux-appimage.sh."""
        data = self.work / "data"
        if not data.exists():
            data.mkdir()
            (data / "ok-player").symlink_to(self.work)
        environment["XDG_DATA_HOME"] = str(data)
        return self.home / ".local/bin/ok-player"

    def until(self, done, what="it"):
        deadline = time.monotonic() + 15
        while not done() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertTrue(done(), f"{what} did not happen")

    def verdict(self, release):
        path = self.work / "update-verdicts" / release["sha256"]
        path = path if path.exists() else path.with_name(path.name + ".checked")
        return path.read_text().strip() if path.exists() else None

    def assert_settled(self):
        """Whatever has happened: the link names a build that is there, and nothing is left over."""
        self.assertTrue(self.target.resolve().is_file())
        self.assertFalse((self.work / "first-start").exists())
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assertEqual(self.stages(), [])

    def opened_list(self):
        return self.work / "opened"

    def opened(self):
        path = self.opened_list()
        return path.read_text().splitlines() if path.exists() else []

    def close(self, release, player, running=None, **more):
        """A player closes: the helper that puts the waiting build in place, watching it."""
        helper = subprocess.Popen(self.command("switch", release["sha256"], str(player.pid), running=running),
                                  env={**os.environ, "HOME": str(self.home), **more},
                                  stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(lambda: helper.poll() is None and helper.kill())
        self.assertEqual(helper.stdout.readline(), "watching\n")
        return helper

    def open_player(self):
        """An open player: a process that holds the lock which every one of them holds."""
        lock = (self.work / ".appimage.lock").open("a")
        fcntl.flock(lock, fcntl.LOCK_SH)
        player = subprocess.Popen(["sleep", "60"], pass_fds=(lock.fileno(),))
        lock.close()
        self.addCleanup(lambda: player.poll() is None and player.kill())
        return player

    def left_behind(self, what, build=OLD_BUILD):
        """What a player of `build` has left when it closed, and it has the lock of its launcher."""
        image = self.work / f"builds/{build}/{name(build)}"
        fuse = self.work / "fuse"
        fuse.touch()
        command = [image, "--mounts", fuse] if what == "mount process" else ["sleep", "60"]
        with (self.work / ".appimage.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            left = subprocess.Popen(command, pass_fds=(lock.fileno(),), env={**os.environ, "APPIMAGE": str(image)})
        self.addCleanup(left.wait)
        self.addCleanup(left.kill)
        if what == "mount process":
            # What /proc lists can be gone when it is read.
            def serves():
                try:
                    return any(os.readlink(file) == str(fuse) for file in Path(f"/proc/{left.pid}/fd").iterdir())
                except FileNotFoundError:
                    return False

            self.until(serves)
        else:
            self.until(lambda: os.readlink(f"/proc/{left.pid}/exe").endswith(("/sleep", "/coreutils")))
        return left

    def quit(self, player):
        player.terminate()
        player.wait(timeout=5)

    def close_beside_another(self, release):
        """A player closes while another one is open: the helper waits for that one."""
        first, second = self.open_player(), self.open_player()
        self.assertEqual(self.keep(release)[0], 0)
        helper = self.close(release, first)
        self.quit(first)
        time.sleep(1)
        self.assertIsNone(helper.poll())
        return helper, second

    def assert_left_alone(self, helper, link=None):
        helper.wait(timeout=30)
        self.assertEqual(self.target.readlink(), link or self.previous)
        self.assertEqual(self.stages(), [])
        self.assertFalse((self.work / "first-start").exists())


class SignedAppImage(Fixture):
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

    def test_build_waits_beside_an_open_player_and_goes_in_when_it_closes(self):
        release = self.release()
        player = self.open_player()
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        self.assertEqual(self.target.readlink(), self.previous)
        self.assertEqual(self.stages(), [])
        waiting = self.work / "waiting" / str(NEW_BUILD) / name(NEW_BUILD)
        self.assertEqual(sha(waiting.read_bytes()), release["sha256"])
        # The second player finds it there, also when the package cannot be had any more.
        (self.feed / release["key"]).unlink()
        self.assertEqual(self.keep(release), (0, "ready\n", ""))

        helper = self.close(release, player)
        time.sleep(0.5)
        self.assertIsNone(helper.poll())
        self.assertEqual(self.target.readlink(), self.previous)
        self.quit(player)
        self.assertEqual(helper.wait(timeout=20), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)
        self.assertEqual(json.loads((self.work / f"builds/{NEW_BUILD}/release.json").read_text()), release)
        self.assertTrue((self.work / self.previous).is_file())
        self.assertFalse(waiting.exists())
        self.assertEqual(self.stages(), [])

    def test_last_of_two_players_installs(self):
        release = self.release()
        first, second = self.open_player(), self.open_player()
        self.assertEqual(self.keep(release)[0], 0)
        helper = self.close(release, first)
        self.quit(first)
        self.assertNotEqual(helper.wait(timeout=30), 0)
        self.assertIn("Another OK Player process", helper.stderr.read())
        self.assertEqual(self.target.readlink(), self.previous)
        helper = self.close(release, second)
        self.quit(second)
        self.assertEqual(helper.wait(timeout=20), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)

    def test_two_players_that_close_together_install_once(self):
        self.two_players_close_together()

    def test_two_players_that_close_together_beside_what_another_has_left(self):
        left = self.left_behind("mount process")
        self.two_players_close_together()
        self.assertIsNone(left.poll())

    def two_players_close_together(self):
        release = self.release()
        players = [self.open_player(), self.open_player()]
        self.assertEqual(self.keep(release)[0], 0)
        helpers = [self.close(release, player) for player in players]
        for player in players:
            player.terminate()
        for player in players:
            player.wait(timeout=5)
        for helper in helpers:
            self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)
        self.assertEqual(sha((self.work / f"builds/{NEW_BUILD}/{name(NEW_BUILD)}").read_bytes()), release["sha256"])
        self.assertTrue((self.work / self.previous).is_file())
        self.assertEqual(self.stages(), [])

    def test_build_that_does_not_start_is_never_installed_and_says_why(self):
        for number, how in enumerate(("falls", "gives up", "says nothing"), start=1):
            with self.subTest(how=how):
                release = self.release(build=NEW_BUILD + number, first_start=number)
                status, line, error = self.keep(release)
                self.assertNotEqual(status, 0)
                self.assertEqual(line, "later\n")
                self.assertIn(f"Build {NEW_BUILD + number} does not start on this computer", error)
                self.assertFalse((self.work / "waiting").exists())
                self.assertEqual(self.stages(), [])
                # It is neither downloaded nor started again.
                (self.feed / release["key"]).unlink()
                self.assertEqual(self.keep(release), (status, "later\n", error))
                self.assertEqual(len(self.starts()), number)
                self.assertEqual(self.target.readlink(), self.previous)
        # The next build has its own chance.
        self.assertEqual(self.keep(self.release(build=NEW_BUILD + 9)), (0, "ready\n", ""))

    def test_first_start_that_was_not_in_time_is_tried_again_without_a_download(self):
        release = self.release()
        busy = self.first_start(OKP_TEST_BUSY="1", OKP_TEST_FIRST_START_MS="1000")
        status, line, error = self.keep(release, env=busy)
        self.assertNotEqual(status, 0)
        self.assertEqual(line, "later\n")
        self.assertIn("tries it again after its next start", error)
        self.assertEqual(len(self.starts()[0]), 2)
        self.assert_gone(self.starts()[0])
        # It does not go in before it has started once.
        player = self.open_player()
        helper = subprocess.run(self.command("switch", release["sha256"], str(player.pid)),
                                capture_output=True, text=True, timeout=20)
        self.assertIn("has not started here yet", helper.stderr)
        self.assertEqual(self.target.readlink(), self.previous)

        (self.feed / release["key"]).unlink()
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        self.assertEqual(len(self.starts()), 2, "once is enough")
        helper = self.close(release, player)
        self.quit(player)
        self.assertEqual(helper.wait(timeout=20), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)

    def test_third_first_start_in_vain_refuses_the_build(self):
        release = self.release()
        killed = self.first_start(OKP_TEST_KILLED="1")
        for expected in ("tries it again", "tries it again", "does not start on this computer"):
            status, line, error = self.keep(release, env=killed)
            self.assertNotEqual(status, 0)
            self.assertEqual(line, "later\n")
            self.assertIn(expected, error)
        self.assertFalse((self.work / "waiting").exists())
        self.assertIn("does not start on this computer", self.keep(release)[2])
        self.assertEqual(len(self.starts()), 3)

    def test_player_that_closes_ends_the_first_start_with_its_children(self):
        release = self.release()
        helper = subprocess.Popen(self.command("keep", release["sha256"], str(os.getpid())),
                                  env=self.first_start(OKP_TEST_BUSY="1"),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(lambda: helper.poll() is None and helper.kill())
        with self.telling_of(helper):
            deadline = time.monotonic() + 20
            while not any(len(line) == 2 for line in self.starts()) and time.monotonic() < deadline:
                time.sleep(0.05)
            processes = self.starts()[0]
            helper.stdin.close()
            self.assert_untouched(helper, within=5)
            self.assert_gone(processes)
        # That says nothing of the build: it is neither lost nor counted.
        self.assertFalse((self.work / "update-verdicts").exists())
        (self.feed / release["key"]).unlink()
        self.assertEqual(self.keep(release), (0, "ready\n", ""))

    def test_full_disk_leaves_everything_as_it_is(self):
        release = self.release()
        full = release["size"] // 2
        status, line, error = self.keep(
            release, restore_signals=False,
            preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_FSIZE, (full, full)))
        self.assertNotEqual(status, 0)
        self.assertEqual(line, "")
        self.assertNotIn("does not start", error)
        self.assertEqual(self.stages(), [])
        self.assertFalse((self.work / "waiting").exists())
        self.assertEqual(self.target.readlink(), self.previous)
        # There is room again.
        self.assertEqual(self.keep(release), (0, "ready\n", ""))

    def test_folders_of_helpers_that_were_ended_are_removed(self):
        self.release()
        dropped, used, unmarked, mine = (self.work / f".okp-update-{which}" for which in ("a", "b", "c", "d"))
        for folder in (dropped, used, unmarked, mine):
            folder.mkdir(mode=0o700)
            (folder / name(NEW_BUILD)).write_bytes(b"x")
        empty, fresh = self.work / ".okp-update-e", self.work / ".okp-update-f"
        for folder in (empty, fresh):
            folder.mkdir(mode=0o700)
        os.utime(empty, (time.time() - 3 * 86400,) * 2)
        (dropped / "gone").mkdir()
        (dropped / "gone/part").write_bytes(b"x")
        for folder in (mine, dropped, used):
            (folder / "claim").write_text("Made by the updater of OK Player.\n")
            (folder / "claim").chmod(0o600)
        (mine / "notes.txt").write_text("mine")
        with (used / "claim").open("a") as claim:
            fcntl.flock(claim, fcntl.LOCK_EX)
            subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assertEqual({path.name[-1] for path in self.stages()}, {"b", "c", "d", "f"})

    def test_download_that_the_disk_has_no_room_for_does_not_begin(self):
        release = self.release()
        package = self.feed / release["key"]
        hidden = package.with_suffix(".hidden")
        package.rename(hidden)  # asking for it would be another error
        status, line, error = self.keep(release, env=self.first_start(OKP_TEST_FREE_BYTES="1000"))
        self.assertNotEqual(status, 0)
        self.assertEqual(line, "later\n")
        self.assertIn("not enough room", error)
        self.assertEqual(self.stages(), [])
        hidden.rename(package)
        self.assertEqual(self.keep(release), (0, "ready\n", ""))

    def test_newer_build_takes_the_place_of_the_candidate(self):
        self.goes_in(self.release())
        self.goes_in(self.release(build=NEW_BUILD + 1))
        self.assertFalse((self.work / f"builds/{NEW_BUILD}").exists())

    def test_candidate_that_the_channel_has_withdrawn_goes_with_the_next_check(self):
        self.goes_in(self.release())
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assert_candidate(NEW_BUILD)
        self.release(build=NEW_BUILD + 1)
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assert_candidate(NEW_BUILD)  # until that one is here
        self.release(build=OLD_BUILD)
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assertFalse((self.work / "first-start").exists())
        self.assertFalse((self.work / f"builds/{NEW_BUILD}").exists())
        self.assertEqual(self.stages(), [])

    def test_folders_with_a_file_of_somebody_else_stay(self):
        release = self.release()
        self.assertEqual(self.keep(release)[0], 0)
        mine = self.work / "waiting/notes.txt"
        mine.write_text("mine")
        status, line, error = self.keep(self.release(build=NEW_BUILD + 1))
        self.assertNotEqual(status, 0)
        self.assertIn("not of an updater", error)
        self.assertEqual(mine.read_text(), "mine")
        mine.unlink()
        self.goes_in(release := self.release(build=NEW_BUILD + 1))
        mine = self.work / "first-start/notes.txt"
        mine.write_text("mine")
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.release(build=OLD_BUILD)
        subprocess.run(self.command("check"), check=True, capture_output=True)
        self.assertEqual(mine.read_text(), "mine")

    def test_folder_with_the_name_of_a_file_of_an_updater_stays(self):
        # In the folder of a build,
        mine = []
        for build, file in ((OLD_BUILD - 1, name(OLD_BUILD - 1)), (OLD_BUILD - 2, "release.json")):
            folder = self.work / f"builds/{build}"
            folder.mkdir(mode=0o700)
            (folder / name(build)).touch()
            (folder / "release.json").write_text(json.dumps({"build": build}))
            (folder / file).unlink()
            (folder / file).mkdir()
            mine.append(folder / file / "notes.txt")
            mine[-1].write_text("mine")
        self.goes_in(self.release())
        self.assertEqual(self.launch(), 0)
        self.assertEqual(self.target.readlink().parent.name, str(NEW_BUILD))
        # and beside the note.
        self.running, self.previous = NEW_BUILD, self.target.readlink()
        release = self.release(build=NEW_BUILD + 1)
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        player = self.open_player()
        helper = self.close(release, player)
        self.quit(player)
        self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
        started = self.work / "first-start/started"
        started.mkdir()
        mine.append(started / "notes.txt")
        mine[-1].write_text("mine")
        (self.work / "update-mode").write_text("off\n")
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened()[-1], f"{NEW_BUILD}|film.mkv")
        self.assertEqual([path.read_text() for path in mine if path.exists()], ["mine"] * 3)

    def test_install_and_relaunch_never_starts_bytes_that_have_changed(self):
        release = self.release()

        def change(stage):
            with (stage / name(NEW_BUILD)).open("ab") as file:
                file.write(b"x")

        status, line, error = self.apply(release, staged=change)
        self.assertEqual(line, "ready\n")
        self.assertNotEqual(status, 0)
        self.assertIn("has changed", error)
        self.until(self.opened, "the player before")
        self.assertEqual(self.opened(), [str(OLD_BUILD)])
        self.assertEqual(self.target.readlink(), self.previous)
        self.assertFalse((self.work / f"builds/{NEW_BUILD}").exists())
        self.assert_settled()
        # That says nothing of the build.
        self.assertEqual(self.apply(release)[0], 0)
        self.assertEqual(self.target.readlink().parent.name, str(NEW_BUILD))

    def test_open_player_is_waited_for_beside_what_another_has_left(self):
        release = self.release()
        left = self.left_behind("mount process")
        helper, other = self.close_beside_another(release)
        lock = (self.work / ".appimage.lock").stat().st_ino
        time.sleep(2)
        self.assertIsNone(helper.poll())
        self.assertFalse((self.work / "first-start").exists())
        self.assertEqual((self.work / ".appimage.lock").stat().st_ino, lock)
        self.quit(other)
        self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)
        self.assertIsNone(left.poll())

    def test_build_whose_files_are_still_mounted_stays(self):
        old = [OLD_BUILD - 2, OLD_BUILD - 1]
        for build in old:
            folder = self.work / f"builds/{build}"
            self.image(build, folder / name(build))
            folder.chmod(0o700)
            (folder / "release.json").write_text(json.dumps({"build": build}))
        left = self.left_behind("mount process", old[0])
        self.goes_in(self.release())
        self.assertEqual(self.launch(), 0)
        self.assertEqual(self.target.readlink().parent.name, str(NEW_BUILD))
        self.assertEqual([(self.work / f"builds/{build}").exists() for build in old], [True, False])
        self.assertIsNone(left.poll())
        # The next one takes it away.
        left.kill()
        left.wait()
        self.running, self.previous = NEW_BUILD, self.target.readlink()
        self.assertEqual(self.apply(self.release(build=NEW_BUILD + 1))[0], 0)
        self.assertFalse((self.work / f"builds/{old[0]}").exists())

    def test_install_and_relaunch_does_not_wait_for_what_a_player_has_left(self):
        left = self.left_behind("mount process")
        status, _, error = self.apply(self.release())
        self.assertEqual(status, 0, error)
        self.assertEqual(self.target.readlink().parent.name, str(NEW_BUILD))
        self.assertIsNone(left.poll())
        self.assert_settled()

    def test_old_builds_go_when_a_new_one_goes_in(self):
        builds = self.work / "builds"

        def put(build, **known):
            folder = builds / str(build)
            folder.mkdir(mode=0o700, exist_ok=True)
            (folder / name(build)).touch()
            (folder / "release.json").write_text(json.dumps({"build": build, **known}))
            return folder

        first = OLD_BUILD - 3
        put(first), put(OLD_BUILD - 2)
        (put(OLD_BUILD - 1) / "notes.txt").write_text("mine")
        (builds / "hotfix").mkdir()
        (builds / str(first - 1)).mkdir()  # nobody knows what that is
        # Both were installed after the one that runs, and somebody went back.
        put(NEW_BUILD), put(NEW_BUILD + 1)
        put(OLD_BUILD - 4, local=True)  # and this one no channel has
        newest = NEW_BUILD + 2
        there = {path.name for path in builds.iterdir()}
        self.goes_in(self.release(build=newest))
        # Until it has opened, the owner may still go back to any of them.
        self.assertEqual({path.name for path in builds.iterdir()}, there | {str(newest)})
        self.assertEqual(self.launch(), 0)
        self.assertEqual({path.name for path in builds.iterdir()},
                         {str(OLD_BUILD - 1), "hotfix", str(first - 1), str(OLD_BUILD - 4), str(OLD_BUILD),
                          str(NEW_BUILD + 1), str(newest)})

    def test_local_build_in_the_place_of_the_published_one_stays(self):
        release = self.release()
        place = self.work / f"builds/{NEW_BUILD}"
        self.image(NEW_BUILD, place / name(NEW_BUILD), first_start=1)
        (place / "release.json").write_text(json.dumps({"build": NEW_BUILD, "local": True}))
        place.chmod(0o700)
        before = (place / name(NEW_BUILD)).read_bytes()
        self.assertEqual(self.keep(release)[1], "later\n")
        self.assertNotEqual(self.apply(release)[0], 0)
        self.assertEqual((place / name(NEW_BUILD)).read_bytes(), before)

    def test_build_that_was_taken_back_does_not_come_back_at_the_close(self):
        # It gets through its first start, and falls when it is opened.
        release = self.release(publish_startup=False)
        self.assertEqual(self.keep(release), (0, "ready\n", ""))
        status, _, error = self.apply(release)
        self.assertNotEqual(status, 0)
        self.assertIn(f"Build {NEW_BUILD} ended before its window. You still have {OLD_BUILD}.", error)
        self.assertEqual(self.target.readlink(), self.previous)
        player = self.open_player()
        self.quit(player)
        helper = subprocess.run(self.command("switch", release["sha256"], str(os.getpid())),
                                capture_output=True, text=True, timeout=20)
        self.assertIn("has not started here yet", helper.stderr)
        self.assertEqual(self.target.readlink(), self.previous)
        status, line, error = self.keep(release)
        self.assertEqual(line, "later\n")
        self.assertIn("does not start on this computer", error)
        self.assertFalse((self.work / "waiting").exists())
        # Another click is another chance.
        self.opened_list().unlink()
        self.assertNotEqual(self.apply(release)[0], 0)
        self.until(lambda: len(self.opened()) == 2)
        self.assertEqual(self.opened(), [str(NEW_BUILD), str(OLD_BUILD)])

    def test_new_launcher_of_the_owner_counts_at_the_close(self):
        release = self.release()
        helper, other = self.close_beside_another(release)
        mine = self.home / ".local/bin/ok-player"
        mine.parent.mkdir(parents=True, exist_ok=True)
        mine.write_text("#!/bin/sh\nexec mine\n")
        self.quit(other)
        self.assert_left_alone(helper)
        self.assertIn("does not try a new build", helper.stderr.read())

    def test_folder_that_only_has_the_names_of_an_updater_stays(self):
        self.release()
        waiting, stage = self.work / "waiting", self.work / ".okp-update-mine"
        for folder in (waiting, stage):
            (folder / "claim").mkdir(parents=True)
            folder.chmod(0o700)
            (folder / "claim/notes.txt").write_text("mine")
        os.utime(stage, (time.time() - 3 * 86400,) * 2)
        self.assertNotEqual(self.keep(self.release())[0], 0)
        subprocess.run(self.command("check"), check=True, capture_output=True)
        for folder in (waiting, stage):
            self.assertEqual((folder / "claim/notes.txt").read_text(), "mine")

    def test_click_during_install_and_relaunch_opens_in_the_new_build(self):
        # One that has seen the note, and one that looked for it a moment before.
        for build, early in ((NEW_BUILD, False), (NEW_BUILD + 1, True)):
            with self.subTest(early=early):
                self.opened_list().unlink(missing_ok=True)
                running = int(self.target.readlink().parent.name)
                clicks = []

                def click():
                    self.until(self.opened, "the first start")
                    if early:
                        clicks.append(subprocess.Popen(
                            ["flock", "--shared", self.work / ".appimage.lock", self.target, "film.mkv"],
                            env={**os.environ, "OKP_TEST_OPENED": str(self.opened_list())}))
                    else:
                        clicks.append(self.launch("film.mkv", wait=False))

                self.running = running
                status, _, error = self.apply(self.release(build=build), click, OKP_TEST_REAL_START="slow")
                self.assertEqual(status, 0, error)
                self.assertEqual(clicks[0].wait(timeout=20), 0)
                self.assertEqual(self.opened(), [str(build), f"{build}|film.mkv"])
                self.assert_settled()

    def test_install_and_relaunch_that_says_nothing_of_the_build_does_not_refuse_it(self):
        release = self.release()
        for how, opened in (("forwards", [NEW_BUILD]), ("is ended", [NEW_BUILD]),
                            ("no display", [NEW_BUILD, OLD_BUILD]), ("ends", [NEW_BUILD, OLD_BUILD])):
            with self.subTest(how=how):
                self.opened_list().unlink(missing_ok=True)
                status, _, error = self.apply(release, OKP_TEST_REAL_START=how)
                self.assertEqual(status != 0, OLD_BUILD in opened, error)
                self.until(lambda: len(self.opened()) == len(opened))
                self.assertEqual(self.opened(), [str(build) for build in opened])
                self.assertNotEqual(self.verdict(release), "refused")
                self.assert_candidate(NEW_BUILD)
        # The next start tries it, whatever Settings says: somebody has chosen it.
        (self.work / "update-mode").write_text("off\n")
        self.assertEqual(self.launch(), 0)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

    def test_install_and_relaunch_that_is_cut_off_is_no_way_back(self):
        for at, step in enumerate(("noted", "moved", "counted", "started", "opened", "linked", "judged")):
            with self.subTest(step=step):
                build = NEW_BUILD + at
                before = self.target.readlink()
                self.running = int(before.parent.name)
                self.opened_list().unlink(missing_ok=True)
                release = self.release(build=build)
                status, _, _ = self.apply(release, OKP_TEST_DIES_AFTER=step, OKP_TEST_FIRST_WINDOW_MS="20000")
                self.assertEqual(status, -signal.SIGKILL)
                # Each player asks for updates when it opens, and takes away what the one that was ended left.
                subprocess.run(self.command("check"), check=True, capture_output=True)
                self.assertEqual(self.stages(), [])
                if step == "noted":
                    # Its bytes were still on their way, and the player finds it again.
                    self.assertEqual(self.launch("film.mkv"), 0)
                    self.assertEqual(self.opened(), [f"{self.running}|film.mkv"])
                    self.assertEqual(self.keep(release, self.running), (0, "ready\n", ""))
                    self.apply(release)
                else:
                    if step == "moved":
                        self.assertEqual(self.keep(release, self.running), (0, "candidate\n", ""))
                    self.assertEqual(self.launch("film.mkv"), 0)
                    first = [str(build)] if step not in ("moved", "counted") else []
                    self.assertEqual(self.opened(), [*first, f"{build}|film.mkv"])
                self.assertEqual(self.target.readlink(), Path(f"builds/{build}/{name(build)}"))
                self.assert_settled()

    def test_build_that_changes_while_another_player_is_open_does_not_go_in(self):
        release = self.release()
        helper, other = self.close_beside_another(release)
        waiting = self.work / "waiting" / str(NEW_BUILD) / name(NEW_BUILD)
        inode = waiting.stat().st_ino
        with waiting.open("r+b") as image:
            image.seek(-1, os.SEEK_END)
            last = image.read(1)
            image.seek(-1, os.SEEK_END)
            image.write(bytes([last[0] ^ 1]))
        self.assertEqual(waiting.stat().st_ino, inode)
        self.quit(other)
        self.assert_left_alone(helper)
        self.assertNotEqual(helper.returncode, 0)

    def test_build_that_is_withdrawn_while_another_player_is_open_does_not_go_in(self):
        for build in (OLD_BUILD, NEW_BUILD + 1):
            with self.subTest(published=build):
                helper, other = self.close_beside_another(self.release())
                self.release(build=build)
                self.quit(other)
                self.assert_left_alone(helper)
                self.assertNotEqual(helper.returncode, 0)

    def test_link_that_the_owner_has_set_stays(self):
        release = self.release()
        older = Path(f"builds/{OLD_BUILD - 1}/{name(OLD_BUILD - 1)}")
        self.image(OLD_BUILD - 1, self.work / older)
        helper, other = self.close_beside_another(release)
        link = self.work / "set-by-hand"
        link.symlink_to(older)
        link.rename(self.target)
        self.quit(other)
        self.assert_left_alone(helper, older)

    def test_what_another_player_has_chosen_in_settings_counts_at_the_close(self):
        for file, value in (("update-mode", "off"), ("update-mode", "ask"),
                            ("skipped-beta", str(NEW_BUILD)), ("update-channel", "stable")):
            with self.subTest(file=file, value=value):
                helper, other = self.close_beside_another(self.release())
                chosen = self.work / file
                chosen.write_text(f"{value}\n")
                self.quit(other)
                self.assert_left_alone(helper)
                chosen.unlink()
        # What does not speak against it does not hold it up.
        helper, other = self.close_beside_another(self.release())
        (self.work / "update-mode").write_text("background\n")
        (self.work / "skipped-beta").write_text(f"{OLD_BUILD}\n")
        (self.work / "update-channel").write_text("beta\n")
        self.quit(other)
        self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
        self.assert_candidate(NEW_BUILD)

    def test_withdrawn_replaced_or_changed_build_does_not_go_in_at_the_close(self):
        for change in ("withdraw", "replace", "offline", "bytes"):
            with self.subTest(change=change):
                release = self.release()
                player = self.open_player()
                self.assertEqual(self.keep(release)[0], 0)
                manifest = self.feed / "ok-player/linux/beta/latest.json"
                waiting = self.work / "waiting" / str(NEW_BUILD) / name(NEW_BUILD)
                if change == "withdraw":
                    self.release(build=OLD_BUILD)
                elif change == "replace":
                    self.release(build=NEW_BUILD + 1)
                elif change == "offline":
                    manifest.unlink()
                else:
                    waiting.write_bytes(waiting.read_bytes() + b"x")
                helper = self.close(release, player)
                self.quit(player)
                self.assertNotEqual(helper.wait(timeout=30), 0)
                self.assertEqual(self.target.readlink(), self.previous)
                for path in manifest.parent.glob("manifests/*.sig"):
                    path.unlink()

    def test_newer_download_takes_the_place_of_the_one_that_waited(self):
        self.assertEqual(self.keep(self.release())[0], 0)
        self.assertEqual(self.keep(self.release(build=NEW_BUILD + 1))[0], 0)
        self.assertEqual({path.name for path in (self.work / "waiting").iterdir()}, {"claim", str(NEW_BUILD + 1)})

    def test_bad_package_never_waits(self):
        status, line, error = self.keep(self.release(bad_package=True))
        self.assertNotEqual(status, 0)
        self.assertEqual(line, "")
        self.assertIn("signature could not be verified", error)
        self.assertFalse((self.work / "waiting").exists())
        self.assertEqual(self.stages(), [])

    def test_player_that_quits_during_the_background_download_ends_it(self):
        release = self.release()
        self.server.delay = 20
        self.server.block_on_close = False
        helper = subprocess.Popen(self.command("keep", release["sha256"], str(os.getpid())),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(lambda: helper.poll() is None and helper.kill())
        deadline = time.monotonic() + 10
        while not self.stages() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertEqual(len(self.stages()), 1)
        helper.stdin.close()
        self.assert_untouched(helper, within=5)
        self.assertFalse((self.work / "waiting").exists())

    def test_restart_now_uses_the_build_that_waits(self):
        release = self.release()
        self.assertEqual(self.keep(release)[0], 0)
        (self.feed / release["key"]).unlink()
        status, phase, error = self.apply(release)
        self.assertEqual((status, phase), (0, "ready\n"), error)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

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
        self.assertIn(f"Build {NEW_BUILD} ended before its window. You still have {OLD_BUILD}.", error)
        self.assertEqual(self.target.readlink(), self.previous)


class FirstStart:
    """A build that has gone in is opened by the launcher for the first time."""

    def test_candidate_that_opens_no_window_is_refused_and_the_one_before_opens(self):
        # Both get through the check without a window, and go in at a close that nobody watches.
        for build, how, options, limit in (
                (NEW_BUILD, "ended before its window", {"publish_startup": False}, "20000"),
                (NEW_BUILD + 1, "did not open a window", {}, "1500")):
            with self.subTest(how=how):
                release = self.release(build=build, **options)
                self.goes_in(release, limit)
                more = {} if options else {"OKP_TEST_REAL_START": "hangs"}
                (self.work / "opened").unlink(missing_ok=True)
                self.assertEqual(self.launch("/films/a b.mkv", "--x", **more), 0)
                self.assertEqual(self.opened(), [f"{build}|/films/a b.mkv|--x", f"{OLD_BUILD}|/films/a b.mkv|--x"])
                self.assertEqual(self.target.readlink(), self.previous)
                self.assertEqual((self.work / "said").read_text(),
                                 f"{OLD_BUILD}\nBuild {build} {how}. You still have {OLD_BUILD}.\n")
                self.assert_settled()
                # It does not come back, neither with the next check nor with the next close.
                status, line, error = self.keep(release)
                self.assertEqual(line, "later\n")
                self.assertIn("does not start on this computer", error)
                self.assertFalse((self.work / "waiting").exists())
                self.assertEqual(self.launch(), 0)
                self.assertEqual(self.opened()[-1], str(OLD_BUILD))

    def test_refusal_outlives_the_folder_of_the_build(self):
        refused = self.release(build=NEW_BUILD + 2, publish_startup=False)
        self.goes_in(refused)
        self.launch()
        self.goes_in(self.release(build=NEW_BUILD + 1))
        self.launch()
        self.assertEqual(self.target.readlink().parent.name, str(NEW_BUILD + 1))
        self.assertFalse((self.work / f"builds/{NEW_BUILD + 2}").exists())
        refused = self.release(build=NEW_BUILD + 2, publish_startup=False)
        self.assertEqual(self.keep(refused)[1], "later\n")

    def test_candidate_that_opens_its_window_is_the_next_start(self):
        release = self.release()
        self.goes_in(release)
        started = time.monotonic()
        self.assertEqual(self.launch("film.mkv", OKP_TEST_REAL_START="slow"), 0)
        self.assertLess(time.monotonic() - started, 12)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|film.mkv"])
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))
        self.assertEqual(self.verdict(release), "opened")
        self.assert_settled()
        # From now on it is a start like any other, also when it fails.
        self.launch(OKP_TEST_REAL_START="is ended")
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

    def test_what_a_closed_player_has_left_is_no_open_player(self):
        for at, what in enumerate(("mount process", "browser")):
            with self.subTest(what=what):
                self.opened_list().unlink(missing_ok=True)
                self.running, self.previous = int(self.target.readlink().parent.name), self.target.readlink()
                left = [self.left_behind(what, self.running)]
                build = NEW_BUILD + at
                self.goes_in(self.release(build=build))
                left.append(self.left_behind(what, self.running))
                self.assertEqual(self.launch("film.mkv"), 0)
                self.assertEqual(self.opened(), [f"{build}|film.mkv"])
                self.assertEqual(self.target.readlink().parent.name, str(build))
                self.assertEqual([it.poll() for it in left], [None, None])
                self.assert_settled()

    def test_build_that_is_installed_during_the_first_start_is_the_next_one(self):
        release = self.release()
        self.goes_in(release)
        newer = NEW_BUILD + 1
        place = self.work / f"builds/{newer}"
        self.image(newer, place / name(newer))
        place.chmod(0o700)
        (place / "release.json").write_text(json.dumps({"build": newer}))
        first = self.launch("first.mkv", wait=False, OKP_TEST_REAL_START="slow")
        self.until(self.opened, "the first start")
        self.set_link(newer)
        self.assertEqual(first.wait(timeout=20), 0)
        self.assertEqual(self.target.readlink().parent.name, str(newer))
        self.assertEqual(self.verdict(release), "opened")
        self.assert_settled()
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|first.mkv", f"{newer}|film.mkv"])

    def test_updater_that_comes_and_hangs_right_before_a_click_keeps_nobody_from_the_player(self):
        # There is no note, so only the lock stands between.
        with (self.work / ".appimage.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertEqual(self.launch("film.mkv", OKP_UPDATER_LIMIT="1"), 0)
        self.assertEqual(self.opened(), [f"{OLD_BUILD}|film.mkv"])

    def test_player_opens_whatever_becomes_of_the_lock(self):
        # An old build, which has no lock but the one that it is given. It says whether it was.
        image = self.work / self.previous
        image.unlink()
        image.write_text('#!/bin/sh\nlock=\n[ ! -e /proc/$$/fd/9 ] || lock="with the lock"\n'
                         'echo "$1 $lock" >>"$OKP_TEST_OPENED"\n')
        image.chmod(0o755)
        lock = self.work / ".appimage.lock"
        shells = [shell for shell in ("dash", "bash", "busybox") if shutil.which(shell)]
        self.assertIn("dash", shells, "it ends where others go on")
        ways = ["as always", "the lock cannot be opened", "an updater hangs"]
        if type(self) is WithTheLauncherOfTheScripts:
            ways.append("there is no flock")  # the other launcher knows its place
        for shell in shells:
            for how in ways:
                with self.subTest(shell=shell, how=how):
                    self.opened_list().unlink(missing_ok=True)
                    environment = {**os.environ, "OKP_TEST_OPENED": str(self.opened_list()), "OKP_UPDATER_LIMIT": "1"}
                    command = [shutil.which(shell), *(["sh"] if shell == "busybox" else []),
                               self.launcher(environment), "a film.mkv"]
                    if how == "there is no flock":
                        environment["PATH"] = "/nonexistent"
                    with contextlib.ExitStack() as undo:
                        if how == "the lock cannot be opened":
                            lock.unlink(missing_ok=True)
                            lock.mkdir()
                            undo.callback(lock.rmdir)
                        elif how == "an updater hangs":
                            updater = undo.enter_context(lock.open("a"))
                            fcntl.flock(updater, fcntl.LOCK_EX)
                        result = subprocess.run(command, env=environment, capture_output=True, text=True, timeout=20)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(self.opened(), ["a film.mkv " + ("with the lock" if how == "as always" else "")])

    def test_old_player_has_the_lock_of_the_launcher(self):
        # As the builds before this one, which take none of their own.
        image = self.work / self.previous
        image.unlink()
        image.write_text("#!/bin/sh\nsleep 3\n")
        image.chmod(0o755)
        player = self.launch(wait=False)
        with (self.work / ".appimage.lock").open("a") as lock:
            def is_held():
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return True
                fcntl.flock(lock, fcntl.LOCK_UN)
                return False

            self.until(is_held, "the lock")
            player.wait(timeout=10)
            self.until(lambda: not is_held(), "the end of it")

    def test_updater_that_hangs_keeps_nobody_from_the_player(self):
        self.goes_in(self.release(), "1500")
        first = self.launch("first.mkv", wait=False, OKP_TEST_REAL_START="hangs")
        self.until(self.opened, "the first start")
        updaters = [int(pid) for pid in Path(f"/proc/{first.pid}/task/{first.pid}/children").read_text().split()]
        for pid in updaters:
            os.kill(pid, signal.SIGSTOP)
            self.addCleanup(lambda pid=pid: Path(f"/proc/{pid}").exists() and os.kill(pid, signal.SIGKILL))
        self.assertEqual(self.launch("film.mkv", OKP_UPDATER_LIMIT="1"), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|first.mkv", f"{OLD_BUILD}|film.mkv"])

    def test_updater_that_is_ended_leaves_no_lock_that_a_click_waits_for(self):
        # Also when the candidate has closed at once, and the process that mounts it is still there.
        for at, step in enumerate(("started", "opened")):
            with self.subTest(step=step):
                self.opened_list().unlink(missing_ok=True)
                self.running, self.previous = int(self.target.readlink().parent.name), self.target.readlink()
                build = NEW_BUILD + at
                self.goes_in(self.release(build=build))
                self.launch("cut.mkv", OKP_TEST_DIES_AFTER=step, OKP_TEST_LEAVES=str(self.work / "fuse"))
                self.until(self.opened, "the first start")
                started = time.monotonic()
                self.assertEqual(self.launch("next.mkv"), 0)
                self.assertLess(time.monotonic() - started, 10)
                self.assertEqual(self.opened(), [f"{build}|cut.mkv", f"{build}|next.mkv"])
                self.assert_settled()

    def test_candidate_has_the_lock_of_every_open_player(self):
        self.goes_in(self.release())
        launcher = self.launch(wait=False, OKP_TEST_REAL_START="slow")
        self.until(lambda: self.target.readlink() != self.previous, "the first window")
        # The one that watched it is gone, so it is its own.
        updater = Path(f"/proc/{launcher.pid}/task/{launcher.pid}/children").read_text().split()
        for pid in updater:
            os.kill(int(pid), signal.SIGKILL)
        launcher.wait(timeout=5)
        with (self.work / ".appimage.lock").open("a") as lock:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    time.sleep(0.1)
            else:
                self.fail("the lock outlives the player")

    def test_start_that_says_nothing_of_the_candidate_does_not_count(self):
        release = self.release(publish_startup=False)
        self.goes_in(release)
        for how in ("forwards", "is ended", "no display"):
            for _ in range(3):
                with self.subTest(how=how):
                    self.opened_list().unlink(missing_ok=True)
                    self.launch("film.mkv", OKP_TEST_REAL_START=how)
                    # Without a display the one before is to say it.
                    after = [f"{OLD_BUILD}|film.mkv"] if how == "no display" else []
                    self.assertEqual(self.opened(), [f"{NEW_BUILD}|film.mkv", *after])
                    self.assert_candidate(NEW_BUILD)
                    self.assertEqual(self.verdict(release), "passed")
        self.launch()
        self.assertEqual(self.verdict(release), "refused")

    def test_candidate_that_ends_in_order_without_a_window_is_tried_twice(self):
        release = self.release()
        self.goes_in(release)
        for new in (1, 1, 0, 0):
            self.opened_list().unlink(missing_ok=True)
            self.assertEqual(self.launch("film.mkv", OKP_TEST_REAL_START="ends"), 0)
            self.assertEqual(self.opened(), [f"{NEW_BUILD}|film.mkv"] * new + [f"{OLD_BUILD}|film.mkv"])
        self.assertEqual(self.verdict(release), "refused")
        self.assert_settled()

    def test_refused_candidate_is_never_started_again(self):
        # Also when the folder with its note has to stay.
        release = self.release(publish_startup=False)
        self.goes_in(release)
        (self.work / "first-start/notes.txt").write_text("mine")
        for click in range(3):
            self.assertEqual(self.launch(str(click)), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|0", *(f"{OLD_BUILD}|{click}" for click in range(3))])
        self.assertEqual(self.verdict(release), "refused")
        self.assertEqual((self.work / "first-start/notes.txt").read_text(), "mine")

    def test_candidate_that_has_opened_and_is_damaged_since_is_not_the_next_start(self):
        for damage in ("changed", "gone"):
            with self.subTest(damage=damage):
                self.opened_list().unlink(missing_ok=True)
                self.goes_in(self.release())
                self.launch("cut.mkv", OKP_TEST_DIES_AFTER="opened")
                image = self.work / f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"
                # In place of the file, because the player still runs from it.
                image.unlink()
                if damage == "changed":
                    image.write_bytes(b"x")
                self.assertEqual(self.launch("film.mkv"), 0)
                self.assertEqual(self.opened(), [f"{NEW_BUILD}|cut.mkv", f"{OLD_BUILD}|film.mkv"])
                self.assertEqual(self.target.readlink(), self.previous)
                self.assert_settled()
                shutil.rmtree(self.work / f"builds/{NEW_BUILD}", ignore_errors=True)

    def test_status_of_the_player_opens_nothing_again(self):
        for at, status in enumerate((113, 114, 126, 127, 3)):
            with self.subTest(status=status):
                self.opened_list().unlink(missing_ok=True)
                build = NEW_BUILD + at
                self.running = int(self.target.readlink().parent.name)
                release = self.release(build=build)
                self.assertEqual(self.keep(release), (0, "ready\n", ""))
                player = self.open_player()
                helper = self.close(release, player)
                self.quit(player)
                self.assertEqual(helper.wait(timeout=30), 0, helper.stderr.read())
                self.assertEqual(self.launch("film.mkv", OKP_TEST_STATUS=str(status)), 3 if status == 3 else 1)
                self.assertEqual(self.opened(), [f"{build}|film.mkv"])

    def test_computer_without_flock_opens_a_player(self):
        tools = self.work / "tools"
        tools.mkdir()
        for tool in ("sh", "env"):
            (tools / tool).symlink_to(shutil.which(tool))
        self.assertEqual(self.launch("film.mkv", PATH=str(tools)), 0)
        self.assertEqual(self.opened(), [f"{OLD_BUILD}|film.mkv"])

    def test_each_of_two_clicks_opens_its_file_once_in_the_player_that_is_left(self):
        for build, how, left in ((NEW_BUILD, "hangs", OLD_BUILD), (NEW_BUILD + 1, "slow", NEW_BUILD + 1)):
            with self.subTest(how=how):
                (self.work / "opened").unlink(missing_ok=True)
                self.goes_in(self.release(build=build), "4000")
                first = self.launch("first.mkv", wait=False, OKP_TEST_REAL_START=how)
                self.until(self.opened, "the first start")
                started = time.monotonic()
                self.assertEqual(self.launch("second.mkv"), 0)
                self.assertLess(time.monotonic() - started, 4 + 5 + 2)
                self.assertEqual(first.wait(timeout=30), 0)
                of = [line for line in self.opened() if line.endswith("second.mkv")]
                self.assertEqual(of, [f"{left}|second.mkv"])
                self.assertEqual(self.opened().count(f"{left}|first.mkv"), 1)
                self.assert_settled()

    def test_ctrl_c_ends_a_candidate_that_hangs_and_does_not_count(self):
        release = self.release()
        self.goes_in(release)
        for _ in range(3):
            (self.work / "opened").unlink(missing_ok=True)
            launcher = self.launch(wait=False, OKP_TEST_REAL_START="hangs")
            self.until(self.opened, "the start")
            leader = self.leader()
            os.killpg(launcher.pid, signal.SIGINT)
            launcher.wait(timeout=10)
            self.assert_gone([leader])
            self.assert_candidate(NEW_BUILD)
        self.assertEqual(self.launch(), 0)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

    def leader(self):
        self.until(lambda: (self.work / "first-start/claim").read_text(), "the note of the process")
        return int((self.work / "first-start/claim").read_text().split()[0])

    def test_start_that_nobody_saw_the_end_of_is_tried_once_more_and_no_further(self):
        release = self.release()
        self.goes_in(release)
        for _ in range(2):
            self.launch(OKP_TEST_REAL_START="hangs", OKP_TEST_DIES_AFTER="started")
            hanging = self.leader()
            self.assertTrue(Path(f"/proc/{hanging}").exists())
            self.assert_candidate(NEW_BUILD)
        # The third click ends what still hangs there, and opens the one before.
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assert_gone([hanging])
        self.assertEqual(self.opened()[-1], f"{OLD_BUILD}|film.mkv")
        self.assertEqual(self.verdict(release), "refused")
        self.assert_settled()

    def test_process_that_only_has_the_number_of_the_candidate_is_left_alone(self):
        self.goes_in(self.release())
        other = self.open_player()
        self.quit(other)
        bystander = subprocess.Popen(["sleep", "60"], start_new_session=True)
        self.addCleanup(bystander.kill)
        # The line of that process, with another moment.
        line = Path(f"/proc/{bystander.pid}/stat").read_text().split()
        line[21] = "1"
        (self.work / "first-start/claim").write_text(" ".join(line))
        self.assertEqual(self.launch(), 0)
        self.assertIsNone(bystander.poll())

    def test_whatever_is_cut_off_the_next_click_opens_a_player(self):
        closing, opening, refusing = ("noted", "moved"), ("counted", "started", "opened", "linked", "judged"), ("refused", "said")
        for at, step in enumerate((*closing, *opening, *refusing)):
            with self.subTest(step=step):
                (self.work / "opened").unlink(missing_ok=True)
                before = self.target.readlink()
                release = self.release(build=NEW_BUILD + at, publish_startup=step not in refusing)
                running = before.parent.name
                self.assertEqual(self.keep(release, running), (0, "ready\n", ""))
                player = self.open_player()
                more = {"OKP_TEST_DIES_AFTER": step} if step in closing else {}
                helper = self.close(release, player, running, OKP_TEST_FIRST_WINDOW_MS="20000", **more)
                self.quit(player)
                self.assertEqual(helper.wait(timeout=30), -signal.SIGKILL if more else 0)
                self.assertEqual(self.target.readlink(), before)
                if not more:
                    self.launch("cut.mkv", OKP_TEST_DIES_AFTER=step)
                    self.assertTrue(self.target.resolve().is_file())
                    if step != "counted":
                        self.until(self.opened, "the first start")
                self.assertEqual(self.launch("next.mkv"), 0)
                self.launch()
                # Each click has started what it should, and nothing twice.
                new, left = release["build"], running if step in refusing else release["build"]
                first = [] if step in (*closing, "counted") else [f"{new}|cut.mkv"]
                self.assertEqual(self.opened(), [*first, f"{left}|next.mkv", str(left)])
                expected = before if step in refusing else Path(f"builds/{release['build']}/{name(release['build'])}")
                self.assertEqual(self.target.readlink(), expected)
                self.assertEqual(self.verdict(release), "refused" if step in refusing else "opened")
                self.assert_settled()

    def test_candidate_goes_even_when_nothing_can_be_written_down(self):
        release = self.release()
        self.goes_in(release, "1500")
        # When the disk is full before, the candidate does not start at all.
        blocks = self.work / "update-verdicts" / release["sha256"]
        blocks.mkdir()
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened(), [f"{OLD_BUILD}|film.mkv"])
        self.assert_candidate(NEW_BUILD)
        blocks.rmdir()
        # And when it fills as it starts, the one before opens all the same.
        self.assertEqual(self.launch("next.mkv", OKP_TEST_REAL_START="hangs", OKP_TEST_BLOCKS=str(blocks)), 0)
        self.assertEqual(self.opened()[1:], [f"{NEW_BUILD}|next.mkv", f"{OLD_BUILD}|next.mkv"])
        self.assertEqual(self.target.readlink(), self.previous)

    def test_candidate_whose_bytes_have_changed_is_never_started(self):
        self.goes_in(self.release())
        image = self.work / f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"
        with image.open("r+b") as file:
            file.seek(-1, os.SEEK_END)
            last = file.read(1)
            file.seek(-1, os.SEEK_END)
            file.write(bytes([last[0] ^ 1]))
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened(), [f"{OLD_BUILD}|film.mkv"])
        self.assertFalse(image.exists())
        self.assert_settled()

    def test_player_that_is_opened_past_the_launcher_leaves_the_candidate_alone(self):
        release = self.release()
        self.goes_in(release)
        (self.feed / release["key"]).unlink()
        self.assertEqual(self.keep(release), (0, "candidate\n", ""))
        player = self.open_player()
        self.launch("film.mkv")  # it hands the file over to the player that is open
        self.assertEqual(self.opened(), [f"{OLD_BUILD}|film.mkv"])
        self.assert_candidate(NEW_BUILD)
        self.quit(player)
        self.launch()
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))

    def test_local_build_with_the_number_of_the_candidate_is_a_start_like_any_other(self):
        release = self.release()
        self.goes_in(release, "1500")
        place = self.work / f"builds/{NEW_BUILD}"
        place.rename(self.work / "aside")
        self.image(NEW_BUILD, place / name(NEW_BUILD))
        link = self.work / "set-by-hand"
        link.symlink_to(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}")
        link.rename(self.target)
        self.assertEqual(self.launch("film.mkv", OKP_TEST_REAL_START="slow"), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|film.mkv"])
        self.assertTrue((place / name(NEW_BUILD)).is_file())
        self.assert_settled()

    def test_candidate_that_nobody_wants_any_more_goes(self):
        for file, value in (("update-mode", "off"), ("skipped-beta", str(NEW_BUILD)), ("update-channel", "stable")):
            with self.subTest(file=file):
                (self.work / "opened").unlink(missing_ok=True)
                self.goes_in(self.release())
                (self.work / file).write_text(f"{value}\n")
                self.launch()
                self.assertEqual(self.opened(), [str(OLD_BUILD)])
                self.assertFalse((self.work / f"builds/{NEW_BUILD}").exists())
                (self.work / file).unlink()
                self.assert_settled()

    def set_link(self, build):
        """What `ok-player --update` does with a build that is there, and an owner by hand."""
        link = self.work / "set-by-hand"
        link.symlink_to(f"builds/{build}/{name(build)}")
        link.rename(self.target)

    def test_build_that_was_installed_after_a_cut_off_start_stays(self):
        self.goes_in(self.release())
        self.launch("cut.mkv", OKP_TEST_DIES_AFTER="opened")
        self.assertEqual(self.target.readlink(), self.previous)
        newer = NEW_BUILD + 1
        place = self.work / f"builds/{newer}"
        self.image(newer, place / name(newer))
        place.chmod(0o700)
        (place / "release.json").write_text(json.dumps({"build": newer}))
        self.set_link(newer)
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|cut.mkv", f"{newer}|film.mkv"])
        self.assertEqual(self.target.readlink().parent.name, str(newer))
        self.assert_settled()

    def test_first_start_that_was_cut_off_is_not_put_in_order_while_somebody_installs(self):
        for at, step in enumerate(("opened", "linked")):
            with self.subTest(step=step):
                self.opened_list().unlink(missing_ok=True)
                self.running, self.previous = int(self.target.readlink().parent.name), self.target.readlink()
                build = NEW_BUILD + at
                self.goes_in(self.release(build=build))
                old = self.work / f"builds/{OLD_BUILD - 1 - at}"
                self.image(OLD_BUILD - 1 - at, old / name(OLD_BUILD - 1 - at))
                old.chmod(0o700)
                (old / "release.json").write_text(json.dumps({"build": OLD_BUILD - 1 - at}))
                self.launch("cut.mkv", OKP_TEST_DIES_AFTER=step)
                self.until(self.opened, "the first start")
                link = self.target.readlink()
                with (self.work / ".appimage.lock").open("a") as lock:
                    def is_free():
                        try:
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        except BlockingIOError:
                            return False
                        return True

                    self.until(is_free, "the end of the player")
                    for _ in range(3):
                        self.assertEqual(self.launch("meanwhile.mkv", OKP_UPDATER_LIMIT="1"), 0)
                    self.assertEqual(self.target.readlink(), link)
                    self.assertTrue(old.exists())
                self.assertEqual(self.launch("next.mkv"), 0)
                self.assertEqual(self.opened()[-1], f"{build}|next.mkv")
                left = {int(folder.name) for folder in (self.work / "builds").iterdir()}
                # The first one has no mark of an updater, so it is not for this one to remove.
                self.assertEqual(left, {OLD_BUILD, self.running, build})
                self.assert_settled()

    def test_click_that_has_waited_for_a_first_start_does_not_begin_another(self):
        self.goes_in(self.release())
        first = self.launch("first.mkv", wait=False, OKP_TEST_REAL_START="ends late")
        self.until(self.opened, "the first start")
        self.assertEqual(self.launch("second.mkv", OKP_TEST_REAL_START="ends late"), 0)
        self.assertEqual(first.wait(timeout=10), 0)
        self.assertEqual(self.opened()[0], f"{NEW_BUILD}|first.mkv")
        self.assertEqual(sorted(self.opened()[1:]), [f"{OLD_BUILD}|first.mkv", f"{OLD_BUILD}|second.mkv"])
        self.assert_candidate(NEW_BUILD)

    def test_what_has_come_of_a_start_is_kept_while_another_updater_hangs(self):
        # As if that were in the middle of writing down what it knows of another build, and had every lock of before.
        verdicts = self.work / "update-verdicts"
        for at, verdict in enumerate(("refused", "opened")):
            with self.subTest(verdict=verdict):
                self.opened_list().unlink(missing_ok=True)
                self.running, self.previous = int(self.target.readlink().parent.name), self.target.readlink()
                build = NEW_BUILD + at
                release = self.release(build=build, publish_startup=verdict == "opened")
                self.goes_in(release)
                (verdicts / ".tmpAAAAAA").write_text("ref")
                with (self.work / ".verdicts.lock").open("a") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX)
                    started = time.monotonic()
                    self.assertEqual(self.launch("film.mkv"), 0)
                    self.assertLess(time.monotonic() - started, 5)
                self.assertEqual(self.verdict(release), verdict)
                self.assert_settled()

    def test_click_that_is_overtaken_by_install_and_relaunch_does_not_start_a_refused_build(self):
        release = self.release(publish_startup=False)
        self.goes_in(release)
        click = self.launch("film.mkv", wait=False, OKP_TEST_STOPS_AFTER="wanted")

        def stopped():
            children = Path(f"/proc/{click.pid}/task/{click.pid}/children").read_text().split()
            states = [Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()[0] for pid in children]
            return [int(pid) for pid, state in zip(children, states) if state == "T"]

        self.until(stopped, "the stop")
        updater, = stopped()
        self.addCleanup(lambda: Path(f"/proc/{updater}").exists() and os.kill(updater, signal.SIGKILL))
        self.assertNotEqual(self.apply(release)[0], 0)
        self.assertEqual(self.verdict(release), "refused")
        before = self.opened()
        os.kill(updater, signal.SIGCONT)
        self.assertEqual(click.wait(timeout=20), 0)
        self.assertEqual(self.opened(), [*before, f"{OLD_BUILD}|film.mkv"])
        self.assertEqual(self.verdict(release), "refused")
        self.assert_settled()

    def test_owner_who_went_back_from_a_candidate_that_was_installed_by_hand(self):
        release = self.release()
        self.goes_in(release)
        self.set_link(NEW_BUILD)
        self.assertEqual(self.launch("film.mkv"), 0)
        self.assertEqual(self.opened(), [f"{NEW_BUILD}|film.mkv"])
        self.assert_settled()
        self.set_link(OLD_BUILD)
        status, line, error = self.keep(release)
        self.assertEqual(line, "later\n")
        self.assertIn("you went back", error)

    def test_owner_who_went_back_is_not_sent_forward_again(self):
        release = self.release()
        self.goes_in(release)
        self.assertEqual(self.launch(), 0)
        link = self.work / "set-by-hand"
        link.symlink_to(self.previous)
        link.rename(self.target)
        for folder in ("there", "gone"):
            with self.subTest(folder=folder):
                status, line, error = self.keep(release)
                self.assertEqual(line, "later\n")
                self.assertIn("you went back", error)
                shutil.rmtree(self.work / f"builds/{NEW_BUILD}", ignore_errors=True)
        # An updater from before there were verdicts has left the folder only.
        self.image(NEW_BUILD, self.work / f"builds/{NEW_BUILD}/{name(NEW_BUILD)}")
        (self.work / f"builds/{NEW_BUILD}").chmod(0o700)
        shutil.rmtree(self.work / "update-verdicts")
        self.assertIn("you went back", self.keep(release)[2])
        shutil.rmtree(self.work / f"builds/{NEW_BUILD}")
        # A click is a choice.
        status, phase, error = self.apply(release)
        self.assertEqual((status, phase), (0, "ready\n"), error)
        self.assertEqual(self.target.readlink(), Path(f"builds/{NEW_BUILD}/{name(NEW_BUILD)}"))


class WithTheLauncherOfTheScripts(FirstStart, Fixture):
    pass


class WithTheLauncherOfTheAppImage(FirstStart, Fixture):
    """The one that the player writes when it installs itself."""

    def install_launcher(self):
        shutil.copy(ROOT / "scripts/launch-installed-appimage.sh", self.launcher({}))

    def launcher(self, _):
        return self.work / "ok-player-launcher"


if __name__ == "__main__":
    unittest.main(verbosity=2)
