#!/usr/bin/env python3
"""Exercise receipt generation against temporary Git history and the publisher's wire format."""
from copy import deepcopy
from pathlib import Path
import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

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

    def operator(self):
        return runpy.run_path(str(SCRIPTS / "publish-feedback-release.py"))

    def review(self):
        return dict(fix=self.job["fix"], platform="macos-arm64", channel="beta")

    def publish_status(self, post, review=None):
        return self.operator()["publish"](review or self.review(), self.repo,
                                           self.store.read, self.signer, post)

    def test_publish_from_admin_only_with_readback(self):
        self.publish()
        for lose_response in (False, True):
            calls = []
            current = dict(self.job["status"], report=self.job["report"])

            def post(body):
                calls.append(body)
                if body["action"] == "status":
                    return deepcopy(current)
                current.update(state="available", version="0.11.0+10.10", revision=2)
                if lose_response:
                    raise TimeoutError
                return {k: v for k, v in current.items() if k != "report"}

            result = self.publish_status(post)
            lookup = dict(action="status", issue_number=87)
            self.assertEqual(calls, [lookup, dict(action="available", issue_number=87,
                                                 revision=1, version="0.11.0+10.10"), lookup])
            self.assertEqual(result["available_revision"], 2)
            self.assertEqual(result["source"], self.release)
            self.assertNotIn("report", result)
            with self.assertRaises(ValueError):
                self.publish_status(post)
            self.assertEqual(calls[3:], [lookup])

    def test_ineligible_status_or_mapping_never_writes(self):
        release = self.publish()
        initial = dict(self.job["status"], report=self.job["report"])
        for status, review in (
            (self.job["status"], self.review()),
            (dict(initial, revision=3), self.review()),
            (dict(initial, state="returned"), self.review()),
            (dict(initial, issue_number=88), self.review()),
            (dict(initial, report=dict(initial["report"], issue_number=88)), self.review()),
            (initial, dict(self.review(), platform="linux-appimage")),
            (initial, dict(self.review(), channel="stable")),
            (initial, dict(self.review(), fix=dict(self.job["fix"], source=self.base))),
            (initial, dict(self.review(), fix=dict(self.job["fix"], release=self.fix))),
        ):
            def post(body):
                self.assertEqual(body, dict(action="status", issue_number=87))
                return deepcopy(status)
            with self.assertRaises(ValueError):
                self.publish_status(post, review)
        del self.store.objects[release["key"]]
        with self.assertRaises(KeyError):
            self.publish_status(post)

    def test_conflict_and_inconsistent_readback_do_not_succeed(self):
        self.publish()
        before = dict(self.job["status"], report=self.job["report"])
        receipt = dict(state="available", version="0.11.0+10.10", issue_number=87, revision=2)
        after = dict(receipt, report=before["report"])
        for reply, observed in (
            (None, after),
            (receipt, before),
            (dict(receipt, issue_number=88), after),
            (receipt, dict(after, revision=3)),
            (receipt, dict(after, version="0.11.0+10.11")),
            (receipt, dict(after, report=dict(after["report"], channel="stable"))),
            (receipt, dict(after, state="returned")),
        ):
            calls = []

            def post(body):
                calls.append(body["action"])
                if body["action"] == "status":
                    return deepcopy(before if len(calls) == 1 else observed)
                if reply is None:
                    raise ValueError("conflict")
                return reply

            with self.assertRaises(ValueError):
                self.publish_status(post)
            self.assertEqual(calls.count("available"), 1)

    def test_untrusted_job_is_rejected_before_admin_request(self):
        for bad in (dict(self.review(), report=self.job["report"]),
                    dict(self.review(), fix=dict(self.job["fix"], issue_number=True)),
                    dict(self.review(), fix=dict(self.job["fix"], revision=0)),
                    dict(self.review(), fix=dict(self.job["fix"], release="short"))):
            with self.assertRaises(ValueError):
                self.publish_status(lambda _: self.fail("unexpected admin call"), bad)

    def test_admin_transport_does_not_follow_redirects_or_accept_ambiguous_replies(self):
        operator = self.operator()
        request = dict(issue_number=87, action="status")
        with patch("http.client.HTTPSConnection") as create:
            conn = create.return_value
            response = conn.getresponse.return_value
            response.headers.get_content_type.return_value = "application/json"
            for status, data in [(301, b"{}"), (409, b"{}"), (503, b"{}"),
                                 (200, b'{"revision":1,"revision":2}'),
                                 (200, b"[" + b" " * 4095 + b"]"), (200, b"[]")]:
                response.status = status
                response.read.return_value = data
                with self.assertRaises(ValueError):
                    operator["progress"]("fixture", request)
            response.status = 200
            response.read.return_value = b'{"revision":1}'
            self.assertEqual(operator["progress"]("fixture", request), {"revision": 1})
            self.assertEqual(create.call_count, 7)
            self.assertEqual(conn.close.call_count, 7)
            create.assert_called_with("pomoi.co", timeout=15)
            method, path, body, headers = conn.request.call_args.args
            self.assertEqual((method, path), ("POST", "/api/admin/feedback/ok-player/progress"))
            self.assertEqual(json.loads(body), request)
            self.assertEqual(headers["Authorization"], "Bearer fixture")
            response.read.assert_called_with(4097)

    def test_no_implicit_write_or_token_in_errors(self):
        cli = str(SCRIPTS / "publish-feedback-release.py")
        for args in ([], ["--apply"]):
            proc = subprocess.run([sys.executable, "-IB", cli, *args], input=b'{"ticket":"private"}',
                                  capture_output=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertEqual(proc.stdout, b"")
            self.assertNotIn(b"private", proc.stderr)
            self.assertNotIn(b"Traceback", proc.stderr)


if __name__ == "__main__":
    unittest.main()
