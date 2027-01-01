#!/usr/bin/env python3
"""Test the release admission checks before the operator's signing key is loaded."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import warnings
import zipfile

SCRIPT = Path(__file__).resolve().parents[1] / "publish-macos-beta.py"
SPEC = importlib.util.spec_from_file_location("macos_beta_publisher", SCRIPT)
publisher = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(publisher)
SOURCE = "1" * 40
KEYCHAIN = "OK Player.app/Contents/Helpers/okp-jellyfin-keychain"
FIXTURE = b"test signed helper"


def entry(name, mode):
    """A ZIP member with Unix permissions, as ditto writes them."""
    info = zipfile.ZipInfo(name)
    info.create_system = 3
    info.external_attr = (0o100000 | mode) << 16
    return info


class DistributionKeychainClient(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="keychain-client-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.app = self.root / "OK Player.app"
        self.output = self.app / "Contents/Helpers/okp-jellyfin-keychain"
        self.client = SCRIPT.parents[1] / "macos/Helpers/okp-jellyfin-keychain.signed"
        # Exercise the packaging decisions on Linux. Real codesign runs on macOS.
        codesign = self.root / "codesign"
        codesign.write_text("""#!/bin/sh
case "$1" in
  --verify) test "$FAIL" != signature ;;
  -dv) echo "CDHash=$HASH" ;;
  -d) echo "designated => $REQUIREMENT" ;;
  *) exit 1 ;;
esac
""")
        codesign.chmod(0o755)

    def package(self, **overrides):
        env = {
            "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
            "OKP_CODESIGN_IDENTITY": publisher.SIGNING_CERTIFICATE,
            "HASH": "80aff669bff64444045f6bb0b7a82d029054a9be",
            "REQUIREMENT": 'identifier "uk.oklabs.ok-player.jellyfin-keychain" and certificate leaf = '
                           f'H"{publisher.SIGNING_CERTIFICATE.lower()}"',
        }
        return subprocess.run(["bash", SCRIPT.with_name("build-macos-jellyfin-keychain.sh"), self.app],
                              env={**env, **overrides}, text=True, capture_output=True)

    def test_default_client_matches_the_distribution_pin(self):
        result = self.package()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), self.client.read_bytes())
        self.assertEqual(hashlib.sha256(self.output.read_bytes()).hexdigest(), publisher.KEYCHAIN_SHA256)
        self.assertEqual(self.output.stat().st_mode & 0o7777, 0o755)

    def test_invalid_explicit_override_never_uses_the_default(self):
        changed = self.root / "changed"
        changed.write_bytes(self.client.read_bytes() + b"changed")
        link = self.root / "link"
        link.symlink_to(self.client)
        for path in ("", self.root, self.root / "absent", changed, link):
            with self.subTest(path=path):
                self.assertNotEqual(self.package(OKP_MACOS_JELLYFIN_HELPER=str(path)).returncode, 0)
                self.assertFalse(self.output.exists())

    def test_signature_cdhash_and_designated_requirement_must_all_match(self):
        for failure in ({"FAIL": "signature"}, {"HASH": "f" * 40}, {"REQUIREMENT": "anchor apple"}):
            with self.subTest(failure=failure):
                self.assertNotEqual(self.package(**failure).returncode, 0)
                self.assertEqual(list(self.output.parent.iterdir()), [])


class MacReleaseAdmission(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="okp-publisher-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        pin = patch.object(publisher, "KEYCHAIN_SHA256", hashlib.sha256(FIXTURE).hexdigest(), create=True)
        pin.start()
        self.addCleanup(pin.stop)

    def make_receipt(self, *, certificate=publisher.SIGNING_CERTIFICATE, source=SOURCE,
                     build="10.9", helper=True, helper_mode=0o755, stamped="self-signed",
                     keychain=FIXTURE, keychain_mode=0o100755, duplicate=False, extra=None):
        (self.root / "source-sha.txt").write_text(SOURCE + "\n")
        requirement = f'identifier "{publisher.BUNDLE_ID}" and certificate leaf = H"{certificate.lower()}"'
        (self.root / "signing.txt").write_text(
            f"mode=self-signed identity={certificate}\ndesignated_requirement={requirement}\n"
        )
        archive = self.root / publisher.FILENAME
        with zipfile.ZipFile(archive, "w") as bundle:
            bundle.writestr("OK Player.app/Contents/Info.plist", plistlib.dumps({
                "CFBundleIdentifier": publisher.BUNDLE_ID,
                "CFBundleVersion": build,
                "CFBundleShortVersionString": "0.11.0",
                "OKPSourceSHA": source,
                "OKPPackageKind": "ZIP preview",
                "OKPUpdateSigningMode": stamped,
                **(extra or {}),
            }))
            bundle.writestr(entry("OK Player.app/Contents/MacOS/ok-player", 0o755), b"player fixture" * 80)
            if helper:
                bundle.writestr(entry("OK Player.app/Contents/MacOS/okp-updater", helper_mode), b"updater fixture")
            if keychain is not None:
                info = entry(KEYCHAIN, 0)
                info.external_attr = keychain_mode << 16
                bundle.writestr(info, keychain)
                if duplicate:
                    with warnings.catch_warnings():
                        warnings.simplefilter("ignore", UserWarning)
                        bundle.writestr(info, keychain)
        image = archive.read_bytes()
        (self.root / "SHA256SUMS.txt").write_text(
            f"{hashlib.sha256(image).hexdigest()}  {publisher.FILENAME}\n"
        )
        return image

    def test_exact_receipt_supplies_the_release_identity(self):
        image = self.make_receipt()
        data, release = publisher.describe(self.root, SOURCE)
        self.assertEqual(data, image)
        self.assertEqual(release, {
            "source": SOURCE, "build": "10.9", "version": "0.11.0", "filename": publisher.FILENAME,
            "sha256": hashlib.sha256(image).hexdigest(), "size": len(image),
        })

    def test_keychain_helper_requires_one_regular_pinned_executable(self):
        for args in ({"keychain": None}, {"keychain": b"fake signed helper"},
                     {"keychain_mode": 0o100644}, {"keychain_mode": 0o120755},
                     {"keychain_mode": 0o104755}, {"duplicate": True}):
            with self.subTest(args=args):
                self.make_receipt(**args)
                with self.assertRaisesRegex(ValueError, "Keychain"):
                    publisher.describe(self.root, SOURCE)

    def test_a_test_build_is_refused(self):
        self.make_receipt(extra={"OKPTestBase": "main 10 (01234567)", "OKPTestRepairs": ["#7"]})
        with self.assertRaisesRegex(ValueError, "test build"):
            publisher.describe(self.root, SOURCE)

    def test_changed_zip_bytes_fail_admission(self):
        self.make_receipt()
        with (self.root / publisher.FILENAME).open("ab") as archive:
            archive.write(b"modified")
        with self.assertRaisesRegex(ValueError, "checksum"):
            publisher.describe(self.root, SOURCE)

    def test_another_self_signed_certificate_is_refused(self):
        self.make_receipt(certificate="A" * 40)
        with self.assertRaisesRegex(ValueError, "persistent macOS signing identity"):
            publisher.describe(self.root, SOURCE)

    def test_receipt_and_bundle_source_must_both_match(self):
        self.make_receipt(source="2" * 40)
        with self.assertRaisesRegex(ValueError, "different source"):
            publisher.describe(self.root, "2" * 40)
        with self.assertRaisesRegex(ValueError, "expected update-capable bundle"):
            publisher.describe(self.root, SOURCE)

    def test_legacy_bundle_without_helper_cannot_publish(self):
        self.make_receipt(helper=False)
        with self.assertRaisesRegex(ValueError, "expected update-capable bundle"):
            publisher.describe(self.root, SOURCE)

    def test_helper_without_execute_permission_cannot_publish(self):
        # The app looks for an executable okp-updater; a plain file means manual updates.
        self.make_receipt(helper_mode=0o644)
        with self.assertRaisesRegex(ValueError, "expected update-capable bundle"):
            publisher.describe(self.root, SOURCE)

    def test_bundle_stamped_ad_hoc_but_signed_with_the_identity_cannot_publish(self):
        self.make_receipt(stamped="ad-hoc")
        with self.assertRaisesRegex(ValueError, "expected update-capable bundle"):
            publisher.describe(self.root, SOURCE)

    def test_a_side_branch_is_not_a_beta_source_even_if_merged(self):
        def git(*args, tree=None):
            return subprocess.check_output(["git", "-C", str(self.root), "-c", "user.name=Test",
                                            "-c", "user.email=test@example.org", *args],
                                           input=tree, text=True).strip()

        git("init", "-q")
        tree = git("mktree", tree="")
        parent = git("commit-tree", tree, "-m", "main")
        side = git("commit-tree", tree, "-p", parent, "-m", "side")
        tip = git("commit-tree", tree, "-p", parent, "-p", side, "-m", "integrated")
        git("update-ref", "refs/remotes/origin/main", tip)
        publisher.require_main_source(self.root, tip)
        publisher.require_main_source(self.root, parent)
        with self.assertRaisesRegex(ValueError, "first-parent"):
            publisher.require_main_source(self.root, side)

    def test_dotted_builds_order_by_both_numeric_components(self):
        self.assertGreater(publisher.build_order("10.10"), publisher.build_order("10.9"))
        self.assertGreater(publisher.build_order("11.0"), publisher.build_order("10.120"))
        self.make_receipt(build="10.01")
        with self.assertRaisesRegex(ValueError, "invalid build"):
            publisher.describe(self.root, SOURCE)


class MacWhatsNewPublication(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="okp-macos-wn-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        pin = patch.object(publisher, "KEYCHAIN_SHA256", hashlib.sha256(FIXTURE).hexdigest(), create=True)
        pin.start()
        self.addCleanup(pin.stop)

    def make_receipt(self, build="4470.1942"):
        helper = MacReleaseAdmission()
        helper.root = self.root
        return helper.make_receipt(build=build)

    def _run_publish_with_fake_store(self, whats_new_file=None):
        put_order = []
        objects = {}

        class FakeStore:
            def read(self, key, limit=512 * 1024 * 1024, missing=False):
                if key in objects:
                    return objects[key]
                if missing:
                    return None
                raise KeyError(key)

            def put(self, key, data, immutable=False):
                put_order.append(key)
                objects[key] = data

        class FakeVerifier:
            def __init__(self, home, key):
                pass

            def verify(self, data, sig):
                pass

        common = publisher.appimage_publisher()
        with patch.object(publisher, "require_main_source"), \
             patch.object(publisher, "appimage_publisher", return_value=common), \
             patch.object(common, "Verifier", FakeVerifier), \
             patch.object(common, "Store", FakeStore), \
             patch.object(common, "sign", side_effect=lambda data, *_a: b"sig:" + hashlib.sha256(data).digest()), \
             patch.object(publisher.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             patch.dict(os.environ, {"OKP_GPG_PRIVATE_KEY": "fake-key"}, clear=False):
            publisher.publish(self.root, SOURCE, whats_new_file=whats_new_file)
        return put_order, objects

    def test_whats_new_uploaded_strictly_before_latest_json_without_changing_latest_schema(self):
        self.make_receipt(build="4470.1942")
        notes_file = self.root / "notes.txt"
        notes_file.write_text(
            "- Первая строка обновления простыми словами.\n"
            "- Вторая строка без лишних подробностей.\n"
            "- Третья строка не должна попасть.\n",
            encoding="utf-8",
        )
        put_order, objects = self._run_publish_with_fake_store(whats_new_file=notes_file)
        wn_key = "ok-player/macos/builds/4470.1942/whats-new.json"
        latest_key = "ok-player/macos/beta/latest.json"
        self.assertIn(wn_key, put_order)
        self.assertIn(latest_key, put_order)
        self.assertLess(put_order.index(wn_key), put_order.index(latest_key))
        wn = json.loads(objects[wn_key].decode("utf-8"))
        self.assertEqual(wn, {
            "schema": 1,
            "build": "4470.1942",
            "source": SOURCE,
            "ru": [
                "Первая строка обновления простыми словами.",
                "Вторая строка без лишних подробностей.",
            ],
        })
        self.assertIsInstance(wn["build"], str)
        latest = json.loads(objects[latest_key].decode("utf-8"))
        self.assertNotIn("whats_new", latest)
        self.assertNotIn("ru", latest)

    def test_missing_whats_new_omits_file_and_does_not_block_release(self):
        self.make_receipt(build="4470.1942")
        put_order, objects = self._run_publish_with_fake_store(whats_new_file=None)
        self.assertNotIn("ok-player/macos/builds/4470.1942/whats-new.json", objects)
        self.assertIn("ok-player/macos/beta/latest.json", put_order)

    def test_validator_rejects_private_details_and_overlong_lines(self):
        cleaned = publisher.normalize_whats_new_ru([
            "Исправление #1912 для приватной сессии.",
            "Путь /tmp/example/path и адрес example.internal и 10.0.0.1.",
            "English-only line without Cyrillic.",
            "А" * 141,
            "Чистая строка для пользователя.",
        ])
        self.assertEqual(cleaned, ["Чистая строка для пользователя."])

    def test_06_whats_new_conflict_and_storage_error_never_stop_release(self):
        self.make_receipt(build="4470.1942")
        notes_file = self.root / "notes.txt"
        notes_file.write_text("Новая строка после правки описания.\n", encoding="utf-8")
        wn_key = "ok-player/macos/builds/4470.1942/whats-new.json"
        old_bytes = b'{"schema":1,"build":"4470.1942","source":"' + SOURCE.encode() + b'","ru":["\xd0\xa1\xd1\x82\xd0\xb0\xd1\x80\xd1\x8b\xd0\xb9 \xd1\x82\xd0\xb5\xd0\xba\xd1\x81\xd1\x82"]}\n'

        # 6a. Conflict: existing whats-new.json stays untouched, latest.json still publishes
        put_order = []
        objects = {wn_key: old_bytes}

        class ConflictStore:
            def read(self, key, limit=512 * 1024 * 1024, missing=False):
                if key in objects:
                    return objects[key]
                if missing:
                    return None
                raise KeyError(key)

            def put(self, key, data, immutable=False):
                put_order.append(key)
                objects[key] = data

        class FakeVerifier:
            def __init__(self, home, key):
                pass
            def verify(self, data, sig):
                pass

        common = publisher.appimage_publisher()
        with patch.object(publisher, "require_main_source"), \
             patch.object(publisher, "appimage_publisher", return_value=common), \
             patch.object(common, "Verifier", FakeVerifier), \
             patch.object(common, "Store", ConflictStore), \
             patch.object(common, "sign", side_effect=lambda data, *_a: b"sig:" + hashlib.sha256(data).digest()), \
             patch.object(publisher.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             patch.dict(os.environ, {"OKP_GPG_PRIVATE_KEY": "fake-key"}, clear=False):
            publisher.publish(self.root, SOURCE, whats_new_file=notes_file)
        self.assertEqual(objects[wn_key], old_bytes)
        self.assertIn("ok-player/macos/beta/latest.json", put_order)

        # 6b. Storage error on whats-new.json upload does not stop release
        put_order2 = []
        objects2 = {}

        class FlakyWhatsNewStore:
            def read(self, key, limit=512 * 1024 * 1024, missing=False):
                if key in objects2:
                    return objects2[key]
                if missing:
                    return None
                raise KeyError(key)

            def put(self, key, data, immutable=False):
                if key.endswith("/whats-new.json"):
                    raise OSError("temporary storage error")
                put_order2.append(key)
                objects2[key] = data

        with patch.object(publisher, "require_main_source"), \
             patch.object(publisher, "appimage_publisher", return_value=common), \
             patch.object(common, "Verifier", FakeVerifier), \
             patch.object(common, "Store", FlakyWhatsNewStore), \
             patch.object(common, "sign", side_effect=lambda data, *_a: b"sig:" + hashlib.sha256(data).digest()), \
             patch.object(publisher.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             patch.dict(os.environ, {"OKP_GPG_PRIVATE_KEY": "fake-key"}, clear=False):
            publisher.publish(self.root, SOURCE, whats_new_file=notes_file)
        self.assertIn("ok-player/macos/beta/latest.json", put_order2)

    def test_07_non_list_ru_and_invalid_utf8_treated_as_no_text(self):
        bad_json = self.root / "bad-ru.json"
        bad_json.write_text(json.dumps({"ru": "Строка текста"}, ensure_ascii=False), encoding="utf-8")
        self.assertEqual(publisher.load_whats_new_ru(self.root, whats_new_file=bad_json), [])

        bad_utf8 = self.root / "bad-utf8.txt"
        bad_utf8.write_bytes(b"\xff\xfe\xfd\xc0")
        self.assertEqual(publisher.load_whats_new_ru(self.root, whats_new_file=bad_utf8), [])

    def test_09_extracts_ru_from_merged_pr_body_via_commit_pull_api(self):
        pr_body = (
            "## Summary\nInternal details.\n\n"
            "## Что нового\n"
            "- English line ignored.\n"
            "- Первая строка из описания PR.\n"
            "- Вторая строка из описания PR.\n"
            "## Testing\nMore details.\n"
        )
        seen_urls = []

        class FakeResp:
            def __enter__(self):
                return self
            def __exit__(self, *args):
                return False
            def read(self, _limit=None):
                return json.dumps({"body": pr_body}, ensure_ascii=False).encode("utf-8")

        def fake_urlopen(req, timeout=20):
            seen_urls.append(req.full_url)
            return FakeResp()

        with patch.dict(os.environ, {
            "GITHUB_API_URL": "https://forge.example/api/v1",
            "GITHUB_REPOSITORY": "BeFeast/ok-player",
            "GITHUB_TOKEN": "tok",
        }, clear=False), patch.object(publisher.urllib.request, "urlopen", side_effect=fake_urlopen):
            lines = publisher.resolve_whats_new_ru(self.root, SOURCE)
        self.assertEqual(seen_urls, [f"https://forge.example/api/v1/repos/BeFeast/ok-player/commits/{SOURCE}/pull"])
        self.assertEqual(lines, [
            "Первая строка из описания PR.",
            "Вторая строка из описания PR.",
        ])


if __name__ == "__main__":
    unittest.main()
