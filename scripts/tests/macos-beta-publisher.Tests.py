#!/usr/bin/env python3
"""Test the release admission checks before the operator's signing key is loaded."""
import hashlib
import importlib.util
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


if __name__ == "__main__":
    unittest.main()
