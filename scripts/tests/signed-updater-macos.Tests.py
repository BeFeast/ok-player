#!/usr/bin/env python3
"""Exercise the real signed updater on macOS: an update that is installed when the player quits.

Usage: signed-updater-macos.Tests.py OKP_UPDATER

Every test has an installation, a feed and a key of its own in a temporary folder. The player is
a small program without a window. Needs the Xcode command line tools and gpg; without gpg nothing
is tested, and the exit status says so.
"""
import base64
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
from threading import Event, Thread
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
SIGNING = ROOT / "scripts/macos-signing-identity.sh"
SOURCE = "1" * 40
OLD, NEW, NEWER = "100.1", "101.1", "102.1"
APP, ARCHIVE = "OK Player.app", "ok-player-macos-arm64.zip"
PLAYER = "Contents/MacOS/ok-player"
WAIT = 40

PLAYER_C = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int receipt(const char *path) {
    FILE *out = fopen(path, "wx");
    if (!out) return 2;
    fprintf(out, "%s\n%s\n", BUILD, SOURCE);
    return fclose(out);
}

static void note(const char *what) {
    const char *path = getenv("OKP_TEST_RECORD");
    FILE *out = path ? fopen(path, "a") : NULL;
    if (!out) return;
    fprintf(out, "%s %s %d\n", what, BUILD, getpid());
    fclose(out);
}

int main(int argc, char **argv) {
    const char *flag = "--verify-update-starts=";
    if (argc == 2 && !strncmp(argv[1], flag, strlen(flag))) {
        char path[2048];
        note("proof");
        if (PROOF == 1) return 3;
        if (PROOF == 2) for (;;) pause();
        if (PROOF == 3) return 0;
        snprintf(path, sizeof path, "%s/started", argv[1] + strlen(flag));
        return receipt(path);
    }
    note("opened");
    if (getenv("OKP_UPDATE_RESTART_ERROR")) note("told of a failure");
    const char *restarted = getenv("OKP_UPDATE_RESTART_RECEIPT");
    if (restarted && PROOF == 5) {
        // Takes the installed bundle away, so that the updater cannot put the old one back there.
        char here[2048], gone[2100];
        snprintf(here, sizeof here, "%s", argv[0]);
        *strstr(here, "/Contents/") = 0;
        snprintf(gone, sizeof gone, "%s.gone", here);
        return rename(here, gone) ? 4 : 1;
    }
    if (restarted) return receipt(restarted);
    for (;;) pause();
}
"""


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def command(*args, **options):
    return subprocess.run([str(a) for a in args], check=True, capture_output=True, **options)


class Feed(SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path.endswith(self.server.slow or "\0"):
            self.server.asked.set()
            self.server.answer.wait(WAIT)
        super().do_GET()


class UpdateAtQuit(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # gpg-agent's socket must fit a short path.
        cls.root = Path(tempfile.mkdtemp(prefix="okp-quit-")).resolve()
        cls.addClassCleanup(shutil.rmtree, cls.root, True)
        cls.make_identity()
        home = cls.root / "g"
        home.mkdir(mode=0o700)
        cls.gpg = ("gpg", "--homedir", home, "--batch", "--yes", "--pinentry-mode", "loopback", "--passphrase", "")
        cls.addClassCleanup(subprocess.run, ["gpgconf", "--homedir", str(home), "--kill", "all"])
        command(*cls.gpg, "--quick-generate-key", "OK Player fixture <test@example.invalid>", "rsa2048", "sign", "1d")
        listing = command(*cls.gpg, "--with-colons", "--fingerprint", text=True).stdout
        cls.fingerprint = next(line.split(":")[9] for line in listing.splitlines() if line.startswith("fpr:"))
        cls.key = cls.root / "key.gpg"
        cls.key.write_bytes(command(*cls.gpg, "--export", cls.fingerprint).stdout)
        (cls.root / "player.c").write_text(PLAYER_C)
        cls.old = cls.bundle(OLD)
        cls.new = {name: cls.release_of(NEW, proof) for proof, name in enumerate(["good", "fails", "hangs", "silent"])}
        cls.new["vanishes"] = cls.release_of(NEW, 5)
        cls.newer = cls.release_of(NEWER, 0)

    @classmethod
    def make_identity(cls):
        folder = cls.root / "identity"
        folder.mkdir(mode=0o700)
        (folder / "cnf").write_text(
            "[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=OK Player updater tests\n"
            "[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\n"
            "extendedKeyUsage=critical,codeSigning\nsubjectKeyIdentifier=hash\n")
        password = os.urandom(20).hex()
        command("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-config", folder / "cnf",
                "-keyout", folder / "key", "-out", folder / "cert")
        command("openssl", "pkcs12", "-export", "-inkey", folder / "key", "-in", folder / "cert", "-out", folder / "p12",
                "-passout", f"pass:{password}", "-keypbe", "PBE-SHA1-3DES", "-certpbe", "PBE-SHA1-3DES", "-macalg", "sha1")
        shown = command("bash", SIGNING, "import", folder, text=True, env={
            **os.environ, "OKP_MACOS_SIGNING_P12_BASE64": base64.b64encode((folder / "p12").read_bytes()).decode(),
            "OKP_MACOS_SIGNING_P12_PASSWORD": password}).stdout
        chosen = dict(line.split("=", 1) for line in shown.splitlines() if line.startswith("OKP_"))
        cls.signing = {**os.environ, **chosen}
        cls.addClassCleanup(subprocess.run, ["bash", str(SIGNING), "cleanup", chosen["OKP_CODESIGN_KEYCHAIN"]])

    @classmethod
    def bundle(cls, build, proof=0):
        app = cls.root / f"build-{build}-{proof}" / APP
        (app / PLAYER).parent.mkdir(parents=True)
        command("cc", f'-DBUILD="{build}"', f'-DSOURCE="{SOURCE}"', f"-DPROOF={proof}", cls.root / "player.c",
                "-o", app / PLAYER)
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "uk.oklabs.ok-player", "CFBundleVersion": build, "OKPSourceSHA": SOURCE,
            "CFBundleExecutable": "ok-player", "CFBundlePackageType": "APPL"}))
        command("bash", SIGNING, "sign", app, env=cls.signing)
        return app

    @classmethod
    def release_of(cls, build, proof):
        """The files of one release, signed once and copied into the feed of a test."""
        app = cls.bundle(build, proof)
        folder = app.parent / "release"
        folder.mkdir()
        package = folder / ARCHIVE
        command("ditto", "-c", "-k", "--keepParent", app, package)
        content = {"source": SOURCE, "build": build, "version": "0.11.0", "filename": ARCHIVE,
                   "sha256": sha(package.read_bytes()), "size": package.stat().st_size}
        (folder / "provenance.json").write_bytes(encode(content))
        manifest = {**content, "provenance_sha256": sha(encode(content)), "schema": 1, "channel": "beta",
                    "key": f"ok-player/macos/builds/{build}/{ARCHIVE}", "fingerprint": cls.fingerprint,
                    "platform": "macos-arm64"}
        (folder / "latest.json").write_bytes(encode(manifest))
        for path in (package, folder / "latest.json"):
            command(*cls.gpg, "--output", str(path) + ".sig", "--detach-sign", path)
        return folder, manifest

    def setUp(self):
        self.work = Path(tempfile.mkdtemp(prefix="t-", dir=self.root))
        self.addCleanup(self.end_players)
        self.target = self.work / APP
        command("ditto", self.old, self.target)
        self.record = self.work / "record"
        self.feed = self.work / "feed"
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), partial(Feed, directory=self.feed))
        self.server.daemon_threads, self.server.block_on_close = True, False
        self.server.slow, self.server.asked, self.server.answer = None, Event(), Event()
        Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.addCleanup(self.server.answer.set)
        self.key_file = self.work / "key.gpg"
        shutil.copy(self.key, self.key_file)

    def end_players(self):
        for line in self.record.read_text().splitlines() if self.record.exists() else []:
            pid = line.split()[2]
            # Someone uses this Mac, and the number may belong to another program by now.
            if self.program(pid).startswith(f"{self.root}/"):
                try:
                    os.kill(int(pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass

    @staticmethod
    def program(pid):
        shown = subprocess.run(["ps", "-o", "comm=", "-p", str(pid)], capture_output=True, text=True, check=False)
        return shown.stdout.strip()

    # the pieces ---------------------------------------------------------------
    def publish(self, release):
        folder, manifest = release
        package = self.feed / manifest["key"]
        package.parent.mkdir(parents=True, exist_ok=True)
        for path in folder.iterdir():
            if path.name.startswith(ARCHIVE) or path.name == "provenance.json":
                shutil.copy(path, package.parent / path.name)
        latest = self.latest()
        (latest.parent / "manifests").mkdir(parents=True, exist_ok=True)
        shutil.copy(folder / "latest.json.sig", latest.parent / "manifests" / f"{sha(encode(manifest))}.sig")
        shutil.copy(folder / "latest.json", latest)
        return manifest

    def latest(self):
        return self.feed / "ok-player/macos/beta/latest.json"

    def environment(self, **more):
        return {**os.environ, "OKP_TEST_RECORD": str(self.record), **{k: str(v) for k, v in more.items()}}

    def open_player(self):
        """Open the installed player, as a viewer does, and wait until it runs."""
        before = len(self.notes("opened"))
        player = subprocess.Popen([self.target / PLAYER], env=self.environment())
        self.addCleanup(lambda: player.poll() is None and (player.kill(), player.wait()))
        self.until("the player runs", lambda: len(self.notes("opened")) > before)
        return player

    def updater(self, action, *extra, **options):
        return subprocess.Popen([UPDATER, f"fixture-{action}", "beta", OLD, SOURCE, self.target,
                                 str(self.server.server_port), self.key_file, *extra],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, **options)

    def staged(self, release="good", **environment):
        """A running player and an updater that holds the update for it."""
        manifest = self.publish(self.new[release])
        player = self.open_player()
        updater = self.updater("install", manifest["sha256"], str(player.pid), env=self.environment(**environment))
        self.addCleanup(lambda: updater.poll() is None and (updater.kill(), updater.wait()))
        self.assertEqual(updater.stdout.readline(), "ready\n")
        return player, updater

    def quit(self, player, updater):
        """What the player does at its end: the word, then nobody listens."""
        updater.stdin.write("quit\n")
        updater.stdin.close()
        updater.stdout.close()
        player.kill()
        player.wait()

    def end(self, updater):
        for pipe in (updater.stdout, updater.stderr):
            self.addCleanup(pipe.close)
        return updater.wait(timeout=WAIT)

    def until(self, what, done, seconds=WAIT):
        end = time.monotonic() + seconds
        while not done():
            self.assertLess(time.monotonic(), end, what)
            time.sleep(0.01)

    def notes(self, what):
        if not self.record.exists():
            return []
        return [tuple(line.split()[1:]) for line in self.record.read_text().splitlines() if line.startswith(what)]

    def stages(self):
        return sorted(self.work.glob(".okp-update-*"))

    def installed(self):
        return self.build_of(self.target)

    def assert_refused(self, updater, reason):
        self.assertEqual(self.end(updater), 1)
        self.assertEqual(updater.stderr.read(), reason + "\n")

    def assert_installed(self, previous=OLD):
        """The new build is in place, and the previous one waits until that has started once."""
        self.assertEqual(self.installed(), NEW)
        stage, = self.stages()
        self.assertEqual(self.build_of(stage / APP), previous)
        self.assertEqual(sorted(path.name for path in stage.iterdir()), [".claim", ".previous", APP])
        # No clean-up takes it before, also when an earlier player asks for one.
        self.clean()
        self.assertEqual(self.stages(), [stage])
        return stage

    def start_is_through(self, stage):
        """What the app does when its first start got to the end."""
        (stage / ".previous").unlink()
        self.clean()

    @staticmethod
    def build_of(app):
        command("codesign", "--verify", "--deep", "--strict", app)
        return plistlib.loads((app / "Contents/Info.plist").read_bytes())["CFBundleVersion"]

    def assert_untouched(self, inode, opened=1):
        self.assertEqual((self.installed(), self.target.stat().st_ino), (OLD, inode))
        self.assertEqual(self.stages(), [])
        self.assertEqual(len(self.notes("opened")), opened, "nobody opens a player here")

    # installed ----------------------------------------------------------------
    def test_a_quit_installs_and_opens_nothing(self):
        player, updater = self.staged()
        self.assertEqual(self.notes("proof"), [])
        self.quit(player, updater)
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        stage = self.assert_installed()
        self.assertEqual(len(self.notes("proof")), 1)
        self.assertEqual([build for build, _ in self.notes("opened")], [OLD])
        self.start_is_through(stage)
        self.assertEqual((self.installed(), self.stages()), (NEW, []))

    def test_a_quit_while_restart_now_asks_the_channel_installs_and_opens_nothing(self):
        player, updater = self.staged()
        self.server.slow = "/latest.json"
        updater.stdin.write("confirm\n")
        updater.stdin.flush()
        self.assertTrue(self.server.asked.wait(WAIT))
        self.quit(player, updater)
        self.server.answer.set()
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        self.assert_installed()
        self.assertEqual([build for build, _ in self.notes("opened")], [OLD])

    def test_the_limit_counts_from_the_word_also_while_restart_now_asks_the_channel(self):
        player, updater = self.staged(OKP_TEST_QUIT_LIMIT_MS=1500)
        inode = self.target.stat().st_ino
        self.server.slow = "/latest.json"
        updater.stdin.write("confirm\n")
        updater.stdin.flush()
        self.assertTrue(self.server.asked.wait(WAIT))
        word = time.monotonic()
        self.quit(player, updater)
        self.assert_refused(updater, "it took too long")
        # The check itself gives up after half a minute. The limit must not begin only then.
        self.assertLess(time.monotonic() - word, 15)
        self.assert_untouched(inode)

    def test_a_quit_while_restart_now_asks_a_channel_that_has_changed_leaves_the_reason(self):
        player, updater = self.staged()
        inode = self.target.stat().st_ino
        self.publish(self.newer)
        self.server.slow = "/latest.json"
        updater.stdin.write("confirm\n")
        updater.stdin.flush()
        self.assertTrue(self.server.asked.wait(WAIT))
        updater.stdin.write("quit\n")
        updater.stdin.close()
        player.kill()
        player.wait()
        self.server.answer.set()
        self.assert_refused(updater, "a newer build replaced it")
        self.assert_untouched(inode)

    def test_restart_now_opens_the_new_build_as_before(self):
        # The player may be one that took over after a build that did not start.
        player, updater = self.staged(OKP_UPDATE_RESTART_ERROR="Build 100.9 did not start.")
        for word, reply in (("confirm", "confirmed\n"), ("commit", None)):
            updater.stdin.write(word + "\n")
            updater.stdin.flush()
            if reply:
                self.assertEqual(updater.stdout.readline(), reply)
        updater.stdin.close()
        player.kill()
        player.wait()
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        self.assertEqual(self.installed(), NEW)
        self.assertEqual([build for build, _ in self.notes("opened")], [OLD, NEW])
        self.assertEqual(self.notes("told of a failure"), [], "that was about another build")
        self.assertEqual(self.notes("proof"), [])
        self.assertEqual(self.stages(), [], "Restart Now has seen the new build start")

    def test_the_backup_that_restart_now_could_not_put_back_stays(self):
        player, updater = self.staged("vanishes")
        for word in ("confirm", "commit"):
            updater.stdin.write(word + "\n")
            updater.stdin.flush()
            if word == "confirm":
                self.assertEqual(updater.stdout.readline(), "confirmed\n")
        updater.stdin.close()
        player.kill()
        player.wait()
        self.assertEqual(self.end(updater), 1)
        stage, = self.stages()
        self.clean()
        self.assertEqual(self.build_of(stage / APP), OLD)

    def test_the_updater_waits_for_the_end_of_the_player(self):
        player, updater = self.staged()
        inode = self.target.stat().st_ino
        self.server.slow = "/latest.json"
        updater.stdin.write("quit\n")
        updater.stdin.close()
        # The player still writes its queue: nobody asks the channel meanwhile. Too short a
        # wait could miss an updater that asks too early, but never accuse a good one.
        self.assertFalse(self.server.asked.wait(0.5))
        self.assertEqual(self.target.stat().st_ino, inode)
        player.kill()
        player.wait()
        self.assertTrue(self.server.asked.wait(WAIT))
        self.server.answer.set()
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        self.assertEqual(self.installed(), NEW)

    # not installed ------------------------------------------------------------
    def test_only_the_very_same_release_is_installed(self):
        for change in ("replaced", "withdrawn", "offline"):
            with self.subTest(change=change):
                self.setUp()
                player, updater = self.staged()
                inode = self.target.stat().st_ino
                if change == "replaced":
                    self.publish(self.newer)
                elif change == "withdrawn":
                    self.publish(self.release_at_old())
                else:
                    self.latest().unlink()
                self.quit(player, updater)
                self.assert_refused(updater, {"replaced": "a newer build replaced it", "withdrawn": "it was withdrawn",
                                              "offline": "the channel could not be checked"}[change])
                self.assert_untouched(inode)
                self.assertEqual(self.notes("proof"), [])

    def release_at_old(self):
        if not hasattr(type(self), "back"):
            shutil.rmtree(self.root / f"build-{OLD}-4", ignore_errors=True)
            type(self).back = self.release_of(OLD, 4)
        return self.back

    def test_no_answer_ends_after_the_limit(self):
        player, updater = self.staged(OKP_TEST_QUIT_LIMIT_MS=1500)
        inode = self.target.stat().st_ino
        self.server.slow = "/latest.json"
        self.quit(player, updater)
        self.assert_refused(updater, "it took too long")
        self.assertTrue(self.server.asked.is_set())
        self.assert_untouched(inode)

    def test_without_the_word_nothing_is_installed(self):
        # A crash, a kill, a log out: stdin closes, and that is all.
        player, updater = self.staged()
        inode = self.target.stat().st_ino
        updater.stdin.close()
        player.kill()
        player.wait()
        self.assertEqual(self.end(updater), 0)
        self.assert_untouched(inode)

    def test_a_quit_during_the_download_cancels_it(self):
        manifest = self.publish(self.new["good"])
        player = self.open_player()
        inode = self.target.stat().st_ino
        self.server.slow = ".zip"
        updater = self.updater("install", manifest["sha256"], str(player.pid), env=self.environment())
        self.assertTrue(self.server.asked.wait(WAIT))
        self.assertEqual(len(self.stages()), 1)
        updater.stdin.write("quit\n")
        updater.stdin.close()
        self.assertEqual(self.end(updater), 0)
        self.assert_untouched(inode)
        updater.stdout.close()

    def test_a_build_that_does_not_prove_itself_never_gets_into_the_place(self):
        for how in ("fails", "hangs", "silent"):
            with self.subTest(how=how):
                self.setUp()
                # Only the one that hangs may run into a limit.
                limits = {"OKP_TEST_PROOF_LIMIT_S": 10} if how == "hangs" else {}
                player, updater = self.staged(how, **limits)
                inode = self.target.stat().st_ino
                self.quit(player, updater)
                self.assert_refused(updater, {"fails": "it did not start (exit status: 3)", "hangs": "it did not start (signal: 14 (SIGALRM))",
                                              "silent": "it started without saying which build it is"}[how])
                self.assert_untouched(inode)
                (_, proof), = self.notes("proof")
                self.until("the proof has ended", lambda: not self.runs(int(proof)))

    def runs(self, pid):
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False

    def test_the_reason_is_in_the_system_log_without_paths(self):
        player, updater = self.staged("fails")
        self.quit(player, updater)
        self.end(updater)
        lines = []

        def logged():
            shown = command("/usr/bin/log", "show", "--last", "2m", "--style", "compact", "--predicate",
                            f"processID == {updater.pid} AND eventMessage CONTAINS 'not installed at quit'", text=True).stdout
            lines[:] = [line for line in shown.splitlines() if "not installed at quit" in line]
            return lines
        self.until("the line is in the log", logged)
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].endswith(f"OK Player update {NEW} was not installed at quit: it did not start "
                                          "(exit status: 3)"), lines[0])

    def test_an_app_that_was_replaced_meanwhile_is_left_alone(self):
        player, updater = self.staged()
        self.target.rename(self.work / "elsewhere")
        command("ditto", self.old, self.target)
        inode = self.target.stat().st_ino
        self.quit(player, updater)
        self.assert_refused(updater, "the installed app has changed")
        self.assert_untouched(inode)

    # opened again -------------------------------------------------------------
    def test_a_player_that_was_opened_again_is_left_alone(self):
        moved = self.work / "moved"
        script = self.work / "hook"
        script.write_text(f"#!/bin/bash\n[ $1 = before ] && touch '{moved}'\n")
        script.chmod(0o700)
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=script)
        inode = self.target.stat().st_ino
        again = self.open_player()
        self.quit(player, updater)
        self.assert_refused(updater, "the player was opened again")
        self.assertFalse(moved.exists(), "the bundles were exchanged, even if only for a moment")
        self.assert_untouched(inode, opened=2)
        self.assertIsNone(again.poll())

    def hook(self, *moments):
        """Open the installed player at these moments of the exchange."""
        script = self.work / "hook"
        script.write_text(f"""#!/bin/bash
case " {' '.join(moments)} " in *" $1 "*) ;; *) exit 0 ;; esac
n=$(grep -c ^opened "$OKP_TEST_RECORD")
'{self.target / PLAYER}' >/dev/null 2>&1 &
while [ "$(grep -c ^opened "$OKP_TEST_RECORD")" -eq "$n" ]; do sleep 0.01; done
""")
        script.chmod(0o700)
        return script

    def executes(self, pid):
        return Path(command("lsof", "-a", "-p", pid, "-d", "txt", "-Fn", text=True).stdout.split("\nn")[1].split("\n")[0])

    def test_an_app_in_quarantine_is_left_to_restart_now(self):
        # The attribute comes when the player runs already: nothing with it may be started here,
        # macOS would ask about it in a window.
        attribute = "0081;00000000;OKPlayerTests;"
        manifest = self.publish(self.new["good"])
        player = self.open_player()
        inode = self.target.stat().st_ino
        command("xattr", "-w", "com.apple.quarantine", attribute, self.target)
        updater = self.updater("install", manifest["sha256"], str(player.pid), env=self.environment())
        self.assertEqual(updater.stdout.readline(), "ready\n")
        self.quit(player, updater)
        self.assert_refused(updater, "the installed app is in quarantine, only Restart Now installs it")
        self.assertEqual(self.notes("proof"), [])
        self.assert_untouched(inode)
        self.assertEqual(command("xattr", "-p", "com.apple.quarantine", self.target, text=True).stdout.strip(), attribute)

    def test_a_quarantine_that_appears_before_the_exchange_counts(self):
        script = self.work / "hook"
        script.write_text(f"#!/bin/bash\n[ $1 = before ] && xattr -w com.apple.quarantine '0081;0;Tests;' '{self.target}'\n")
        script.chmod(0o700)
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=script)
        inode = self.target.stat().st_ino
        self.quit(player, updater)
        self.assert_refused(updater, "the installed app is in quarantine, only Restart Now installs it")
        self.assertEqual(len(self.notes("proof")), 1)
        self.assert_untouched(inode)

    def test_a_build_that_changed_after_its_proof_does_not_get_the_place(self):
        script = self.work / "hook"
        script.write_text(f"#!/bin/bash\n[ $1 = proved ] && echo x >> '{self.work}'/.okp-update-*/'{APP}/{PLAYER}'\n")
        script.chmod(0o700)
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=script)
        inode = self.target.stat().st_ino
        self.quit(player, updater)
        self.assert_refused(updater, "the signature of the update is not valid")
        self.assert_untouched(inode)

    def test_the_limit_also_ends_a_last_look_that_hangs(self):
        script = self.work / "hook"
        script.write_text("#!/bin/bash\n[ $1 != proved ] || exec sleep 30 >/dev/null 2>&1\n")
        script.chmod(0o700)
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=script, OKP_TEST_QUIT_LIMIT_MS=5000)
        inode = self.target.stat().st_ino
        word = time.monotonic()
        self.quit(player, updater)
        self.assert_refused(updater, "it took too long")
        self.assertLess(time.monotonic() - word, 20, "it waited for the tool")
        self.assertEqual(len(self.notes("proof")), 1)
        self.assert_untouched(inode)

    def test_a_player_opened_just_before_the_exchange_gets_its_build_back(self):
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=self.hook("before"))
        inode = self.target.stat().st_ino
        self.quit(player, updater)
        self.assert_refused(updater, "the player was opened again")
        self.assert_untouched(inode, opened=2)
        _, again = self.notes("opened")
        self.assertEqual(again[0], OLD)
        self.assertTrue(self.runs(int(again[1])))
        self.assertEqual(self.executes(again[1]), self.target / PLAYER)

    def test_a_player_opened_just_after_the_exchange_keeps_the_new_build(self):
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=self.hook("after"))
        self.quit(player, updater)
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        self.assert_installed()
        _, again = self.notes("opened")
        self.assertEqual(again[0], NEW)
        self.assertTrue(self.runs(int(again[1])))

    def test_with_a_player_on_each_build_nothing_is_moved_or_removed(self):
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=self.hook("before", "after"))
        self.quit(player, updater)
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        stage = self.assert_installed()
        _, previous, new = self.notes("opened")
        self.assertEqual((previous[0], new[0]), (OLD, NEW))
        self.assertEqual(self.executes(previous[1]), stage / APP / PLAYER)
        self.start_is_through(stage)
        self.assert_removed_only_when_free(stage, previous[1])
        self.assertEqual(self.installed(), NEW)

    def assert_removed_only_when_free(self, stage, pid):
        """Nothing is removed under a player that still runs from there."""
        self.assertEqual(self.stages(), [stage])
        self.assertTrue((stage / APP / PLAYER).exists())
        os.kill(int(pid), signal.SIGKILL)
        self.until("that player has ended", lambda: not self.runs(int(pid)))
        self.clean()
        self.assertEqual(self.stages(), [])

    def test_a_player_opened_during_the_way_back_of_an_exchange_keeps_its_files(self):
        # One before the exchange, so the previous build gets its place back; and one on the new
        # build just before that, which goes into the folder with it.
        player, updater = self.staged(OKP_TEST_EXCHANGE_HOOK=self.hook("before", "back"))
        self.quit(player, updater)
        self.assert_refused(updater, "the player was opened again")
        self.assertEqual(self.installed(), OLD)
        _, previous, new = self.notes("opened")
        self.assertEqual((previous[0], new[0]), (OLD, NEW))
        stage, = self.stages()
        self.assertEqual(self.executes(new[1]), stage / APP / PLAYER)
        self.clean()
        self.assert_removed_only_when_free(stage, new[1])

    # the first start ----------------------------------------------------------
    def installed_at_quit(self):
        player, updater = self.staged()
        self.quit(player, updater)
        self.assertEqual(self.end(updater), 0, updater.stderr.read())
        return self.assert_installed()

    def go_back(self, pid):
        """What the new build asks for at its second start, before it is an app."""
        updater = subprocess.run([UPDATER, "fixture-back", "beta", NEW, SOURCE, self.target, str(self.server.server_port),
                                  self.key_file, str(pid)], env=self.environment(), capture_output=True, text=True,
                                 check=False, timeout=WAIT)
        return updater.returncode, updater.stdout, updater.stderr

    def test_a_build_that_did_not_get_through_its_first_start_gives_the_place_back(self):
        stage = self.installed_at_quit()
        failed = self.open_player()
        (stage / ".tried").touch()
        self.assertEqual(self.go_back(failed.pid), (0, "back\n", ""))
        self.assertEqual(self.installed(), OLD)
        self.assertEqual(self.build_of(stage / APP), NEW)
        self.assertEqual(self.notes("opened")[-1][0], NEW, "who asked opens the previous build itself")
        # It still runs from the folder, until it becomes the previous build.
        self.clean()
        self.assertEqual(self.stages(), [stage])
        failed.kill()
        failed.wait()
        self.clean()
        self.assertEqual((self.installed(), self.stages()), (OLD, []))

    def test_there_is_no_way_back_before_an_attempt_or_after_a_good_start(self):
        stage = self.installed_at_quit()
        inode = self.target.stat().st_ino
        failed = self.open_player()
        nothing = (1, "", "There is no previous build to go back to.\n")
        self.assertEqual(self.go_back(failed.pid), nothing)
        (stage / ".tried").touch()
        (stage / ".previous").rename(self.work / "note")
        self.assertEqual(self.go_back(failed.pid), nothing)
        self.assertEqual((self.installed(), self.target.stat().st_ino), (NEW, inode))

    def test_another_player_on_the_failed_build_keeps_it_in_place(self):
        stage = self.installed_at_quit()
        failed, other = self.open_player(), self.open_player()
        (stage / ".tried").touch()
        self.assertEqual(self.go_back(failed.pid), (1, "", "Another player runs from this build.\n"))
        self.assertEqual(self.installed(), NEW)
        self.assertIsNone(other.poll())
        other.kill()
        other.wait()
        self.assertEqual(self.go_back(failed.pid)[0], 0)
        self.assertEqual(self.installed(), OLD)

    def test_a_damaged_previous_build_does_not_get_the_place(self):
        stage = self.installed_at_quit()
        failed = self.open_player()
        (stage / ".tried").touch()
        with (stage / APP / PLAYER).open("ab") as program:
            program.write(b"x")
        status, said, error = self.go_back(failed.pid)
        self.assertEqual((status, said), (1, ""))
        self.assertIn("codesign failed", error)
        self.assertEqual(self.installed(), NEW)

    def test_a_clean_up_that_cannot_find_out_leaves_the_previous_build(self):
        stage = self.installed_at_quit()
        information = self.target / "Contents/Info.plist"
        for name, broken, repair in (
                ("the installed build cannot be read", lambda: information.chmod(0), lambda: information.chmod(0o644)),
                ("the note cannot be read", lambda: (stage / ".previous").chmod(0), lambda: (stage / ".previous").chmod(0o600)),
                ("the note is cut off", lambda: (stage / ".previous").write_text("{"), lambda: None)):
            with self.subTest(name):
                broken()
                self.clean()
                self.assertEqual(self.stages(), [stage])
                self.assertEqual(self.build_of(stage / APP), OLD)
                repair()

    def test_the_way_back_of_another_build_is_no_way_back(self):
        # The viewer has put a copy of his own there since.
        stage = self.installed_at_quit()
        shutil.rmtree(self.target)
        command("ditto", self.old, self.target)
        self.clean()
        self.assertEqual((self.installed(), self.stages()), (OLD, []), stage)

    # cleaning up --------------------------------------------------------------
    def clean(self):
        updater = self.updater("clean", env=self.environment())
        out, error = updater.communicate(timeout=WAIT)
        self.assertEqual((updater.returncode, out), (0, ""), error)

    def test_an_updater_that_is_ended_in_the_middle_leaves_nothing_half_done(self):
        player, updater = self.staged("hangs", OKP_TEST_PROOF_LIMIT_S=15)
        inode = self.target.stat().st_ino
        self.clean()
        self.assertEqual(len(self.stages()), 1, "an updater that waits keeps its folder")
        self.quit(player, updater)
        self.until("the new build is being tried", lambda: self.notes("proof"))
        self.clean()
        self.assertEqual(len(self.stages()), 1, "an updater at work keeps its folder")
        updater.kill()
        self.end(updater)
        self.assertEqual((self.installed(), self.target.stat().st_ino), (OLD, inode))
        self.assertEqual(len(self.stages()), 1)
        # Nobody ends it: it has a time of its own.
        (_, proof), = self.notes("proof")
        self.until("the proof has ended by itself", lambda: not self.runs(int(proof)))
        self.clean()
        self.assert_untouched(inode)

    def test_folders_of_others_stay(self):
        earlier = self.work / ".okp-update-earlier"
        earlier.mkdir(mode=0o700)
        (earlier / "file").write_text("an updater without a claim")
        elsewhere = self.work / "elsewhere"
        elsewhere.mkdir(mode=0o700)
        (elsewhere / ".claim").touch()
        (self.work / ".okp-update-link").symlink_to(elsewhere)
        (self.work / "other").mkdir(mode=0o700)
        (self.work / "other/.claim").touch()
        self.clean()
        for path in (earlier / "file", elsewhere / ".claim", self.work / ".okp-update-link", self.work / "other/.claim"):
            self.assertTrue(path.exists(), path)


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.platform != "darwin":
        sys.exit("usage, on macOS: signed-updater-macos.Tests.py OKP_UPDATER")
    UPDATER = Path(sys.argv.pop(1)).resolve()
    if not shutil.which("gpg"):
        print("NOT RUN: gpg is missing, so no release can be signed. Nothing was tested.", file=sys.stderr)
        sys.exit(75)
    unittest.main(verbosity=2)
