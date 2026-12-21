#!/usr/bin/env python3
"""The packaging check that a macOS ZIP gets in-app updates instead of manual ones."""
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest
import zipfile

SCRIPT = Path(__file__).resolve().parents[1] / "check-macos-update-bundle.py"
APP = "OK Player.app/Contents"


def entry(name, mode):
    info = zipfile.ZipInfo(name)
    info.create_system = 3
    info.external_attr = (0o100000 | mode) << 16
    return info


class UpdateCapableBundle(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="okp-update-bundle-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def build(self, *, signed="self-signed", stamped="self-signed", helper_mode=0o755,
              helper=True, package_kind="ZIP preview"):
        identity = " identity=" + "C" * 40 if signed == "self-signed" else ""
        signing = self.root / "signing.txt"
        signing.write_text(f"mode={signed}{identity}\ndesignated_requirement=fixture\n")
        archive = self.root / "ok-player-macos-arm64.zip"
        plist = {"CFBundleIdentifier": "uk.oklabs.ok-player", "OKPUpdateSigningMode": stamped}
        if package_kind:
            plist["OKPPackageKind"] = package_kind
        with zipfile.ZipFile(archive, "w") as bundle:
            bundle.writestr(f"{APP}/Info.plist", plistlib.dumps(plist))
            bundle.writestr(entry(f"{APP}/MacOS/ok-player", 0o755), b"player")
            if helper:
                bundle.writestr(entry(f"{APP}/MacOS/okp-updater", helper_mode), b"updater")
        return archive, signing

    def run_check(self, *extra):
        archive, signing = extra[0]
        return subprocess.run([sys.executable, "-I", str(SCRIPT), str(archive), str(signing), *extra[1:]],
                              capture_output=True, text=True)

    def test_identity_signed_bundle_with_executable_updater_gets_in_app_updates(self):
        result = self.run_check(self.build(), "--require-self-signed")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "signing_mode=self-signed in_app_updates=yes")

    def test_stamp_that_disagrees_with_the_signature_is_refused(self):
        # The manual-updates regression: signed with the identity, stamped ad hoc.
        result = self.run_check(self.build(stamped="ad-hoc"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("OKPUpdateSigningMode='ad-hoc', but the app was signed self-signed", result.stderr)
        self.assertIn("in_app_updates=no", result.stdout)

    def test_missing_or_non_executable_updater_is_refused(self):
        for options, message in [({"helper": False}, "no okp-updater"),
                                 ({"helper_mode": 0o644}, "okp-updater is not an executable")]:
            result = self.run_check(self.build(**options))
            self.assertEqual(result.returncode, 1)
            self.assertIn(message, result.stderr)

    def test_consistent_ad_hoc_build_passes_but_is_never_publishable(self):
        build = self.build(signed="ad-hoc", stamped="ad-hoc")
        result = self.run_check(build)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "signing_mode=ad-hoc in_app_updates=no")
        refused = self.run_check(build, "--require-self-signed")
        self.assertEqual(refused.returncode, 1)
        self.assertIn("not signed with the persistent identity", refused.stderr)

    def test_bundle_not_marked_as_a_zip_package_is_refused(self):
        result = self.run_check(self.build(package_kind=None))
        self.assertEqual(result.returncode, 1)
        self.assertIn("does not mark the bundle as a ZIP package", result.stderr)

    def test_signing_receipt_without_a_mode_is_an_error(self):
        archive, signing = self.build()
        signing.write_text("designated_requirement=fixture\n")
        result = self.run_check((archive, signing))
        self.assertEqual(result.returncode, 1)
        self.assertIn("does not name the signing mode", result.stderr)


if __name__ == "__main__":
    unittest.main()
