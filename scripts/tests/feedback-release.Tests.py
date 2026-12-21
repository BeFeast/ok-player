#!/usr/bin/env python3
"""Exercise receipt generation against temporary Git history and the publisher's wire format."""
from copy import deepcopy
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
proof = runpy.run_path(str(SCRIPTS / "feedback-release.py"))
common = proof["common"]
mac = proof["mac"]
fixtures = runpy.run_path(str(SCRIPTS / "tests/linux-appimage.Tests.py"))


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.repo = Path(scratch.name)
        self.git("init", "-q", "-b", "main")
        self.base, self.fix, self.release = [self.commit(label) for label in ("before", "fix", "publish")]
        self.git("update-ref", "refs/remotes/origin/main", self.release)
        self.job = dict(
            report=dict(app="ok-player", issue_number=87, os="macOS", arch="aarch64", channel="beta",
                        source=self.base, build="10.9"),
            fix=dict(issue_number=87, source=self.fix, release=self.release, revision=1),
            status=dict(issue_number=87, state="in-progress", revision=1),
        )
        self.signer = fixtures["DigestSigner"]()
        self.store = fixtures["MemoryStore"]()

    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.repo, *args], text=True).strip()

    def commit(self, message):
        self.git("-c", "user.email=test@example.invalid", "-c", "user.name=Fixture",
                 "-c", "commit.gpgSign=false", "commit", "--allow-empty", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def publish(self, linux=False, **overrides):
        image = fixtures["fixture"](1) if linux else b"test zip" * 200
        if linux:
            meta = common.identity(self.release, 11, image)
            release = common.descriptor(meta, "beta")
            prefix = common.PREFIX
        else:
            prefix = mac["PREFIX"]
            filename = mac["FILENAME"]
            meta = dict(source=self.release, build="10.10", version="0.11.0", filename=filename,
                        size=len(image), sha256=common.digest(image))
            release = dict(meta, schema=1, platform="macos-arm64", channel="beta",
                           fingerprint=common.FINGERPRINT, key=f"{prefix}/builds/10.10/{filename}",
                           provenance_sha256=common.digest(common.encode(meta)))
        release.update(overrides)
        archive = release["key"].rsplit("/", 1)[0]
        common.publish_signed_archive(self.store, archive, meta["filename"], image, common.encode(meta),
                                      common.encode(release), self.signer.sign, self.signer)
        common.publish_channel(self.store, release, self.signer.sign, self.signer, prefix=prefix,
                               order=int if linux else mac["build_order"])
        return release

    def check(self, read=None):
        return proof["prepare"](self.job, self.repo, read or self.store.read, self.signer)

    def test_merge_alone_is_not_a_release(self):
        with self.assertRaises((KeyError, ValueError)):
            self.check()

    def test_exact_apple_build_and_revision(self):
        release = self.publish()
        result = self.check()
        self.assertEqual(result["request"], dict(issue_number=87, action="available",
                                                  revision=1, version="0.11.0+10.10"))
        self.assertEqual(result["sha256"], release["sha256"])
        self.assertEqual(result["source"], self.release)

    def test_appimage_uses_its_own_payload_and_build_order(self):
        self.job["report"].update(os="linux", arch="x86_64", build="0.11.0-beta.0.10")
        self.publish(linux=True)
        self.assertEqual(self.check()["request"]["version"], "0.11.0-beta.0.11")
        self.job["report"]["build"] = "0.11.0-beta.0.11"
        with self.assertRaises(ValueError):
            self.check()

    def test_appimage_uses_only_explicit_channels_and_never_borrows_beta(self):
        self.job["report"].update(os="linux", arch="x86_64", build="0.11.0-beta.0.10", channel="stable")
        beta = self.publish(linux=True)
        with self.assertRaises((ValueError, KeyError)):
            self.check()
        common.publish_channel(self.store, dict(beta, channel="stable"), self.signer.sign, self.signer)
        self.assertEqual(self.check()["channel"], "stable")
        for label in ("Linux", "Linux beta", "preview"):
            self.job["report"]["channel"] = label
            with self.assertRaises(ValueError):
                self.check()

    def test_wrong_report_fix_or_status_is_rejected(self):
        self.publish()
        original = deepcopy(self.job)
        for section, key, value in (
            ("report", "app", "other"), ("report", "issue_number", 88), ("report", "channel", "preview"),
            ("report", "arch", "x86_64"), ("report", "build", "10.11"),
            ("report", "source", self.fix), ("report", "ticket", "private"),
            ("fix", "source", self.base), ("fix", "source", "a"*40),
            ("fix", "release", self.fix), ("fix", "revision", 4),
            ("status", "state", "returned"), ("status", "revision", True),
            ("status", "issue_number", 89),
        ):
            with self.subTest(section=section, key=key):
                self.job = deepcopy(original)
                self.job[section][key] = value
                with self.assertRaises(ValueError):
                    self.check()

    def test_unrelated_commit_and_shallow_clone(self):
        self.publish()
        self.git("checkout", "-q", "--detach", self.base)
        self.job["fix"]["source"] = self.commit("unrelated")
        with self.assertRaises(ValueError):
            self.check()
        self.job["fix"]["source"] = self.fix
        (self.repo / ".git/shallow").write_text(self.base + "\n")
        with self.assertRaises(ValueError):
            self.check()

    def test_no_receipt_for_missing_or_changed_objects(self):
        self.publish()
        for key in list(self.store.objects):
            if key.endswith(("/release.json", "/release.json.sig", "/latest.json.sig")):
                continue
            with self.subTest(key=key):
                data = self.store.objects.pop(key)
                with self.assertRaises((ValueError, KeyError)):
                    self.check()
                self.store.objects[key] = data + b"x"
                with self.assertRaises((KeyError, ValueError)):
                    self.check()
                self.store.objects[key] = data

    def test_signed_wrong_platform_and_channel_change_during_download(self):
        self.publish(platform="linux-appimage")
        with self.assertRaises(ValueError):
            self.check()
        self.store = fixtures["MemoryStore"]()
        release = self.publish()

        def read(key, **kwargs):
            if key == release["key"]:
                self.store.objects[common.channel_key("beta", mac["PREFIX"])] = b"changed"
            return self.store.read(key, **kwargs)
        with self.assertRaises(ValueError):
            self.check(read)


if __name__ == "__main__":
    unittest.main()
