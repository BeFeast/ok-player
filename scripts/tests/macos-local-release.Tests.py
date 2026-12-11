#!/usr/bin/env python3
"""The local signed macOS release: the parts that run without a Mac, a keychain or R2."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_")[:-3], ROOT / "scripts" / name)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release = load("macos-local-release.py")
runtime = load("generate-macos-runtime.py")
SHA = "0123456789abcdef0123456789abcdef01234567"
CREDENTIALS = {"OKP_GPG_PRIVATE_KEY": "private-key-value", "OKP_GPG_PASSPHRASE": "passphrase-value",
               "R2_ENDPOINT": "endpoint-value", "R2_ACCESS_KEY_ID": "key-id-value",
               "R2_SECRET_ACCESS_KEY": "secret-value"}


def receipt_dir(root):
    root.mkdir(parents=True, exist_ok=True)
    (root / "ok-player-macos-arm64.zip").write_bytes(b"zip" * 400)
    (root / "SHA256SUMS.txt").write_text("checksums\n")
    (root / "source-sha.txt").write_text(SHA + "\n")
    (root / "signing.txt").write_text("mode=self-signed\n")
    (root / "build.log").write_text("log\n")
    (root / "OK Player.app" / "Contents").mkdir(parents=True)
    (root / "OK Player.app" / "Contents" / "Info.plist").write_text("plist")
    return root


def tar_with(*members):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for info, data in members:
            archive.addfile(info, io.BytesIO(data) if data is not None else None)
    return buffer.getvalue()


class SourceResolution(unittest.TestCase):
    def test_main_and_commit_forms_are_accepted(self):
        self.assertEqual(release.parse_source("main"), "main")
        self.assertEqual(release.parse_source("0123abc"), "0123abc")
        self.assertEqual(release.parse_source(SHA), SHA)

    def test_branch_names_tags_and_uppercase_are_refused(self):
        for value in ("origin/main", "v0.11.0", "HEAD", "0123AB" + "c" * 34, "abc", "g" * 40, ""):
            with self.subTest(value=value), self.assertRaises(release.ReleaseError):
                release.parse_source(value)

    def test_publication_needs_the_full_sha(self):
        self.assertEqual(release.require_full_sha(SHA), SHA)
        for value in (SHA[:12], SHA + "0", SHA.upper(), "main"):
            with self.subTest(value=value), self.assertRaises(release.ReleaseError):
                release.require_full_sha(value)

    def test_resolution_against_a_real_repository(self):
        with tempfile.TemporaryDirectory() as temp:
            upstream, clone = Path(temp) / "upstream", Path(temp) / "clone"
            env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
            git = lambda repo, *args: subprocess.run(["git", "-C", repo, *args], check=True, env=env,
                                                     capture_output=True, text=True).stdout.strip()
            subprocess.run(["git", "init", "-q", "-b", "main", upstream], check=True)
            git(upstream, "commit", "-q", "--allow-empty", "-m", "one")
            first = git(upstream, "rev-parse", "HEAD")
            subprocess.run(["git", "clone", "-q", upstream, clone], check=True)
            git(upstream, "commit", "-q", "--allow-empty", "-m", "two")
            tip = git(upstream, "rev-parse", "HEAD")
            # `main` means the remote's main after a fetch, not the stale local checkout.
            self.assertEqual(release.resolve_source(clone, "main", "origin"), tip)
            self.assertEqual(release.resolve_source(clone, first[:9], "origin"), first)
            self.assertTrue(release.on_main(clone, first, "origin"))
            git(upstream, "checkout", "-q", "-b", "topic")
            git(upstream, "commit", "-q", "--allow-empty", "-m", "side")
            side = git(upstream, "rev-parse", "HEAD")
            git(clone, "fetch", "-q", "origin", "topic")
            self.assertFalse(release.on_main(clone, side, "origin"))
            with self.assertRaises(release.ReleaseError):
                release.resolve_source(clone, "f" * 40, "origin")


class Staging(unittest.TestCase):
    def test_keys_live_under_the_macos_staging_prefix(self):
        self.assertEqual(release.staging_keys(SHA), (
            f"ok-player/macos/staging/{SHA}/receipt.tar",
            f"ok-player/macos/staging/{SHA}/receipt.tar.sha256",
        ))
        with self.assertRaises(release.ReleaseError):
            release.staging_keys("../" + SHA[:37])

    def test_receipt_round_trip_skips_the_app_bundle(self):
        with tempfile.TemporaryDirectory() as temp:
            source = receipt_dir(Path(temp) / "out")
            data = release.pack_receipt(source)
            target = Path(temp) / "in"
            target.mkdir()
            names = release.unpack_receipt(data, target)
            self.assertEqual(names, ["SHA256SUMS.txt", "build.log", "ok-player-macos-arm64.zip",
                                     "signing.txt", "source-sha.txt"])
            self.assertEqual((target / "ok-player-macos-arm64.zip").read_bytes(), b"zip" * 400)
            # Neutral metadata: the same output packs to the same bytes.
            self.assertEqual(release.pack_receipt(source), data)

    def test_output_without_the_zip_is_not_packed(self):
        with tempfile.TemporaryDirectory() as temp:
            source = receipt_dir(Path(temp))
            (source / "ok-player-macos-arm64.zip").unlink()
            with self.assertRaises(release.ReleaseError):
                release.pack_receipt(source)

    def test_unsafe_entries_are_refused_before_anything_is_written(self):
        link = tarfile.TarInfo("signing.txt")
        link.type, link.linkname = tarfile.SYMTYPE, "/etc/passwd"
        traversal = tarfile.TarInfo("../escape.txt")
        traversal.size = 1
        nested = tarfile.TarInfo("dir/file.txt")
        nested.size = 1
        first = tarfile.TarInfo("source-sha.txt")
        first.size = 1
        for bad in ((link, None), (traversal, b"x"), (nested, b"x")):
            with self.subTest(name=bad[0].name), tempfile.TemporaryDirectory() as temp:
                with self.assertRaises(release.ReleaseError):
                    release.unpack_receipt(tar_with((first, b"x"), bad), temp)
                self.assertEqual(list(Path(temp).iterdir()), [])


class ChecksumVerification(unittest.TestCase):
    def test_matching_sidecar_passes(self):
        data = b"receipt bytes"
        self.assertEqual(release.sidecar(data),
                         f"{hashlib.sha256(data).hexdigest()}  receipt.tar\n".encode())
        self.assertEqual(release.verify_receipt(data, release.sidecar(data)),
                         hashlib.sha256(data).hexdigest())

    def test_changed_receipt_is_refused(self):
        with self.assertRaisesRegex(release.ReleaseError, "corrupt"):
            release.verify_receipt(b"receipt bytes!", release.sidecar(b"receipt bytes"))

    def test_malformed_sidecar_is_refused(self):
        digest = hashlib.sha256(b"x").hexdigest()
        for text in (b"", digest.encode(), f"{digest}  other.tar".encode(), b"zz  receipt.tar",
                     f"{digest}  receipt.tar extra".encode()):
            with self.subTest(text=text), self.assertRaisesRegex(release.ReleaseError, "malformed"):
                release.verify_receipt(b"x", text)


class Credentials(unittest.TestCase):
    def test_publish_names_every_missing_credential_and_no_value(self):
        env = {"R2_ENDPOINT": "endpoint-value", "R2_SECRET_ACCESS_KEY": ""}
        with self.assertRaises(release.ReleaseError) as caught:
            release.require_publish_credentials(env)
        message = str(caught.exception)
        for name in ("OKP_GPG_PRIVATE_KEY", "OKP_GPG_PASSPHRASE", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"):
            self.assertIn(name, message)
        self.assertNotIn("R2_ENDPOINT", message)
        self.assertNotIn("endpoint-value", message)

    def test_an_empty_gpg_passphrase_is_a_value(self):
        release.require_publish_credentials({**CREDENTIALS, "OKP_GPG_PASSPHRASE": ""})

    def test_publish_refuses_before_touching_r2(self):
        stderr = io.StringIO()
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(release, "load", side_effect=AssertionError("R2 was reached")), \
                contextlib.redirect_stderr(stderr):
            self.assertEqual(release.main(["publish", "--source", SHA]), 1)
        self.assertIn("OKP_GPG_PRIVATE_KEY", stderr.getvalue())

    def test_r2_values_come_from_the_environment_then_the_keychain(self):
        asked = []

        def keychain(account):
            asked.append(account)
            return {"access-key-id": "keychain-id", "secret-access-key": "keychain-secret"}.get(account)

        values = release.r2_credentials({"R2_ENDPOINT": "env-endpoint", "R2_ACCESS_KEY_ID": "env-id"}, keychain)
        self.assertEqual(values, {"R2_ENDPOINT": "env-endpoint", "R2_ACCESS_KEY_ID": "env-id",
                                  "R2_SECRET_ACCESS_KEY": "keychain-secret"})
        self.assertEqual(asked, ["secret-access-key"])

    def test_missing_r2_value_names_the_variable_and_keychain_item(self):
        with self.assertRaises(release.ReleaseError) as caught:
            release.r2_credentials({"R2_ENDPOINT": "env-endpoint"}, lambda account: None)
        message = str(caught.exception)
        self.assertIn("R2_ACCESS_KEY_ID (or keychain item service ok-player-r2, account access-key-id)", message)
        self.assertIn("R2_SECRET_ACCESS_KEY", message)
        self.assertNotIn("env-endpoint", message)


class FakeStore:
    def __init__(self, objects):
        self.objects = dict(objects)
        self.deleted = []
        self.client = self

    def read(self, key, limit=None, missing=False):
        if key not in self.objects:
            if missing:
                return None
            raise KeyError(key)
        return self.objects[key]

    def delete_object(self, Bucket, Key):
        self.deleted.append((Bucket, Key))
        del self.objects[Key]


class PublishFlow(unittest.TestCase):
    def publish(self, objects, *extra):
        store = FakeStore(objects)
        common = mock.Mock(BUCKET="bucket", Store=lambda: store)
        seen = {}

        def run(command, **kwargs):
            artifact = Path(command[command.index("--artifact") + 1])
            seen["files"] = sorted(path.name for path in artifact.iterdir())
            seen["command"] = [str(part) for part in command]

        with mock.patch.dict(os.environ, CREDENTIALS, clear=True), \
                mock.patch.object(release, "load", return_value=common), \
                mock.patch.object(release, "require_boto3"), \
                mock.patch.object(release.shutil, "which", return_value="/bin/true"), \
                mock.patch.object(release, "run", side_effect=run), \
                contextlib.redirect_stdout(io.StringIO()) as out, \
                contextlib.redirect_stderr(io.StringIO()) as err:
            code = release.main(["publish", "--source", SHA, *extra])
        return code, store, seen, out.getvalue() + err.getvalue()

    def staged(self):
        with tempfile.TemporaryDirectory() as temp:
            data = release.pack_receipt(receipt_dir(Path(temp)))
        tar_key, sidecar_key = release.staging_keys(SHA)
        return {tar_key: data, sidecar_key: release.sidecar(data)}

    def test_verified_receipt_is_published_and_staging_removed(self):
        code, store, seen, output = self.publish(self.staged())
        self.assertEqual(code, 0)
        self.assertIn("ok-player-macos-arm64.zip", seen["files"])
        self.assertTrue(seen["command"][1].endswith("scripts/publish-macos-beta.py"))
        self.assertEqual(seen["command"][-2:], ["--source", SHA])
        self.assertEqual(store.objects, {})
        for value in CREDENTIALS.values():
            self.assertNotIn(value, output)

    def test_keep_staging_leaves_the_objects(self):
        code, store, _, _ = self.publish(self.staged(), "--keep-staging")
        self.assertEqual(code, 0)
        self.assertEqual(store.deleted, [])

    def test_corrupt_receipt_is_not_published(self):
        objects = self.staged()
        tar_key, _ = release.staging_keys(SHA)
        objects[tar_key] = objects[tar_key][:-1] + b"!"
        code, store, seen, output = self.publish(objects)
        self.assertEqual(code, 1)
        self.assertEqual(seen, {})
        self.assertEqual(store.deleted, [])
        self.assertIn("corrupt", output)

    def test_nothing_staged_is_a_clear_refusal(self):
        code, _, seen, output = self.publish({})
        self.assertEqual(code, 1)
        self.assertEqual(seen, {})
        self.assertIn("Nothing is staged", output)


class Arguments(unittest.TestCase):
    def test_build_defaults(self):
        args = release.build_parser().parse_args(["build", "--source", "main"])
        self.assertEqual((args.source, args.stage, args.remote, args.build_number), ("main", False, "origin", "0"))
        self.assertEqual(args.keychain.name, "ok-player-signing.keychain-db")

    def test_build_with_everything(self):
        args = release.build_parser().parse_args([
            "build", "--source", SHA, "--work", "w", "--keychain", "k.keychain-db",
            "--remote", "forgejo", "--build-number", "7", "--stage"])
        self.assertEqual((args.source, str(args.work), str(args.keychain), args.remote, args.build_number, args.stage),
                         (SHA, "w", "k.keychain-db", "forgejo", "7", True))

    def test_refused_arguments(self):
        for argv in (["build"], ["build", "--source", "origin/main"], ["publish", "--source", "main"],
                     ["publish", "--source", SHA[:10]], ["build", "--source", "main", "--build-number", "x"],
                     []):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit) as caught:
                release.build_parser().parse_args(argv)
            self.assertEqual(caught.exception.code, 2)

    def test_build_refuses_off_a_mac(self):
        with mock.patch.object(release.sys, "platform", "linux"), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(release.main(["build", "--source", "main"]), 1)
        self.assertIn("Mac", err.getvalue())


class Boto3Floor(unittest.TestCase):
    def test_versions_without_if_none_match_are_refused(self):
        self.assertFalse(release.boto3_supports_conditional_put("1.34.162"))
        self.assertFalse(release.boto3_supports_conditional_put("1.35.5"))
        self.assertTrue(release.boto3_supports_conditional_put("1.35.6"))
        self.assertTrue(release.boto3_supports_conditional_put("1.40.0"))

    def test_the_forgejo_publish_step_pins_a_boto3_that_has_if_none_match(self):
        workflow = (ROOT / ".forgejo/workflows/macos-pr-check.yml").read_text()
        step = workflow[workflow.index("- name: Publish the signed macOS Beta update"):]
        step = step[:step.index("\n      - name:")]
        pins = re.findall(r"boto3==([0-9.]+)", step)
        self.assertEqual(len(pins), 1, "the publish step must install one pinned boto3")
        self.assertTrue(release.boto3_supports_conditional_put(pins[0]))
        # The interpreter that runs the publisher is the one the pin was installed into.
        self.assertRegex(step, r'publish-venv/bin/python"? scripts/publish-macos-beta\.py')


class RuntimePins(unittest.TestCase):
    WORKFLOW = ROOT / ".github/workflows/macos-player-preview.yml"

    def test_the_hosted_workflow_assembles_the_runtime_with_the_shared_pins(self):
        workflow = self.WORKFLOW.read_text()
        step = workflow[workflow.index("- name: Assemble the pinned libmpv runtime from upstream"):]
        step = step[:step.index("\n      - name:")]
        self.assertIn("scripts/generate-macos-runtime.py", step)
        # No second copy of a pin anywhere in the workflow that could drift from the script.
        for pin in (runtime.RUNTIME_SHA256, runtime.HEADERS_SHA256, runtime.PROVENANCE_SHA256,
                    runtime.RUNTIME_URL, runtime.HEADERS_URL):
            self.assertNotIn(pin, workflow)

    def test_the_local_build_uses_the_workflow_rust_toolchain(self):
        toolchain = release.workflow_value(self.WORKFLOW.read_text(), "RUST_TOOLCHAIN")
        rust = (ROOT / ".forgejo/workflows/rust.yml").read_text()
        self.assertIn(f"--default-toolchain {toolchain} ", rust)
        with self.assertRaises(release.ReleaseError):
            release.workflow_value("env:\n  A: 1\n", "RUST_TOOLCHAIN")

    def test_provenance_records_each_dylib_and_detects_tampering(self):
        def macho(install_name):
            name = install_name.encode() + b"\0"
            command = struct.pack("<4I", 0xD, 24 + len(name), 24, 0) + struct.pack("<2I", 0, 0) + name
            header = struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 6, 1, len(command), 0, 0)
            return header + command

        with tempfile.TemporaryDirectory() as temp:
            prefix = Path(temp)
            (prefix / "lib").mkdir()
            (prefix / "lib" / "libmpv.dylib").write_bytes(macho("@rpath/libmpv.dylib"))
            (prefix / "lib" / "._libmpv.dylib").write_bytes(b"AppleDouble")
            document = json.loads(runtime.provenance(prefix))
            self.assertEqual(document["upstream_sha256"], runtime.RUNTIME_SHA256)
            self.assertEqual(document["matching_header_archive_sha256"], runtime.HEADERS_SHA256)
            self.assertEqual([lib["name"] for lib in document["libraries"]], ["libmpv.dylib"])
            self.assertEqual(document["libraries"][0]["load_commands"],
                             [{"command": "0xd", "value": "@rpath/libmpv.dylib"}])
            # A prefix whose provenance does not hash to the pin is never reused.
            (prefix / "provenance.json").write_bytes(runtime.provenance(prefix))
            self.assertFalse(runtime.is_complete(prefix))

    def test_a_download_that_differs_from_its_pin_is_refused(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "libs.tar.gz"
            path.write_bytes(b"not the runtime")
            with self.assertRaises(runtime.PinError):
                runtime.require_sha256(path, runtime.RUNTIME_SHA256)


if __name__ == "__main__":
    unittest.main(verbosity=2)
