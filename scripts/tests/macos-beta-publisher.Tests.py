#!/usr/bin/env python3
"""Test the release admission checks before the operator's signing key is loaded."""
import hashlib
import importlib.util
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
                     keychain=FIXTURE, keychain_mode=0o100755, duplicate=False):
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


if __name__ == "__main__":
    unittest.main()
