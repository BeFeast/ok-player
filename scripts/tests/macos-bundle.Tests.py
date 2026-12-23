#!/usr/bin/env python3
"""The macOS bundle: version from git, final identity and document types in Info.plist, and the app icon."""
import importlib.util
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
PLIST_SCRIPT = ROOT / "scripts" / "generate-macos-info-plist.py"
ICON_SCRIPT = ROOT / "scripts" / "generate-macos-icon.py"
TEMPLATE = ROOT / "macos" / "Info.plist"
ICON = ROOT / "macos" / "Resources" / "OKPlayer.icns"

spec = importlib.util.spec_from_file_location("generate_macos_icon", ICON_SCRIPT)
icon = importlib.util.module_from_spec(spec)
spec.loader.exec_module(icon)

# The PNG images of the macOS iconset, by ICNS element type. No icp4/icp5: macOS 26
# renders PNG data in those 16 and 32 pixel elements as noise.
ICONSET = {"ic11": 32, "ic12": 64, "ic07": 128,
           "ic13": 256, "ic08": 256, "ic14": 512, "ic09": 512, "ic10": 1024}


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True,
                          text=True).stdout.strip()


def commit(repo, message):
    git(repo, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q",
        "--allow-empty", "-m", message)
    return git(repo, "rev-parse", "HEAD")


# The shape okp-core's okp-macos-document-types writes (its own tests pin the content).
DOCUMENT_TYPES = {
    "CFBundleDocumentTypes": [
        {"CFBundleTypeName": "Video", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Default",
         "LSItemContentTypes": ["public.movie", "org.matroska.mkv"]},
        {"CFBundleTypeName": "Audio", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Default",
         "LSItemContentTypes": ["public.audio", "public.mp3"]},
        {"CFBundleTypeName": "Folder", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate",
         "LSItemContentTypes": ["public.folder"]},
        {"CFBundleTypeName": "Playlist", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate",
         "LSItemContentTypes": ["public.m3u-playlist"]},
    ],
    "UTImportedTypeDeclarations": [
        {"UTTypeIdentifier": "org.matroska.mkv", "UTTypeDescription": "Matroska video",
         "UTTypeConformsTo": ["public.movie"],
         "UTTypeTagSpecification": {"public.filename-extension": ["mkv"]}},
    ],
    "CFBundleURLTypes": [
        {"CFBundleTypeRole": "Viewer", "CFBundleURLName": "uk.oklabs.ok-player",
         "CFBundleURLSchemes": ["ok-player"]},
    ],
}


def stamp(repo, build_number="0", template=TEMPLATE, document_types=None, main="HEAD"):
    """Run the generator as the build script does; return (exit code, plist or None, stderr)."""
    with tempfile.TemporaryDirectory() as scratch:
        output = Path(scratch, "Info.plist")
        types = Path(scratch, "document-types.plist")
        types.write_bytes(plistlib.dumps(DOCUMENT_TYPES if document_types is None else document_types))
        result = subprocess.run([sys.executable, str(PLIST_SCRIPT), str(template), str(output),
                                 "--repo", str(repo), "--build-number", build_number, "--main", main,
                                 "--document-types", str(types)],
                                capture_output=True, text=True)
        info = plistlib.loads(output.read_bytes()) if output.exists() else None
    return result.returncode, info, result.stderr


class BundleVersionTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.repo = Path(self.scratch.name, "repo")
        self.repo.mkdir()
        git(self.repo, "init", "-q", "-b", "trunk")

    def tearDown(self):
        self.scratch.cleanup()

    def test_version_comes_from_the_nearest_release_tag_and_the_build_number(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v0.10.14")
        commit(self.repo, "two")
        git(self.repo, "tag", "v0.11.0-beta.1")
        commit(self.repo, "three")
        head = commit(self.repo, "four")
        # Tags of other lanes are not product versions.
        git(self.repo, "tag", "linux-v9.9.9-linux-alpha.1")
        git(self.repo, "tag", "windows-candidate")
        code, info, stderr = stamp(self.repo, "57")
        self.assertEqual(code, 0, stderr)
        self.assertEqual(info["CFBundleShortVersionString"], "0.11.0")
        self.assertEqual(info["CFBundleVersion"], "4.57")
        self.assertEqual(info["OKPSourceRevision"], f"v0.11.0-beta.1-2-g{head[:7]}")
        self.assertEqual(info["OKPSourceSHA"], head)

    def test_a_later_commit_gets_a_higher_bundle_version(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.2.3")
        _, earlier, _ = stamp(self.repo, "9")
        commit(self.repo, "two")
        _, later, _ = stamp(self.repo, "9")
        self.assertEqual(earlier["CFBundleVersion"], "1.9")
        self.assertEqual(later["CFBundleVersion"], "2.9")
        self.assertEqual(later["CFBundleShortVersionString"], "1.2.3")

    def test_without_a_release_tag_the_build_fails_instead_of_inventing_a_version(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "linux-v0.1.0")
        code, info, stderr = stamp(self.repo)
        self.assertNotEqual(code, 0)
        self.assertIsNone(info)
        self.assertIn("no v<major>.<minor>.<patch> tag", stderr)

    def test_a_shallow_clone_is_refused(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.0.0")
        commit(self.repo, "two")
        shallow = Path(self.scratch.name, "shallow")
        subprocess.run(["git", "clone", "-q", "--depth=1", f"file://{self.repo}", str(shallow)],
                       check=True, capture_output=True)
        code, _, stderr = stamp(shallow)
        self.assertNotEqual(code, 0)
        self.assertIn("shallow", stderr)

    def combine(self, key):
        """A repair merged the way the shared test build merges it."""
        tip = git(self.repo, "rev-parse", "HEAD")
        git(self.repo, "checkout", "-q", "--detach", "main")
        commit(self.repo, "part one")
        repair = commit(self.repo, "part two")
        merged = git(self.repo, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit-tree",
                     f"{tip}^{{tree}}", "-p", tip, "-p", repair, "-m", f"Combine {key}")
        git(self.repo, "checkout", "-q", "--detach", merged)

    def test_a_test_build_is_marked_and_numbered_below_every_beta_of_its_base(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.0.0")
        base = commit(self.repo, "two")
        git(self.repo, "branch", "-f", "main")
        self.combine("ok-player#1509")
        self.combine("card:31")
        code, info, stderr = stamp(self.repo, "10", main="main")
        self.assertEqual(code, 0, stderr)
        self.assertEqual(info["CFBundleVersion"], "1.1000010")
        self.assertEqual(info["OKPReleaseChannel"], "Test build")
        self.assertEqual(info["OKPTestBase"], f"main 2 ({base[:8]})")
        self.assertEqual(info["OKPTestRepairs"], ["#1509", "card 31"])
        commit(self.repo, "by hand")
        self.assertEqual(stamp(self.repo, main="main")[1]["OKPTestRepairs"], ["#1509", "card 31", "1 other commit"])

    def test_a_build_of_main_carries_no_mark_even_when_main_has_moved_on(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.0.0")
        source = commit(self.repo, "two")
        commit(self.repo, "three")
        git(self.repo, "branch", "-f", "main")
        git(self.repo, "checkout", "-q", "--detach", source)
        _, info, stderr = stamp(self.repo, "7", main="main")
        self.assertEqual(info["CFBundleVersion"], "2.7", stderr)
        self.assertEqual(info["OKPReleaseChannel"], "Beta")
        self.assertNotIn("OKPTestBase", info)
        self.assertNotIn("OKPTestRepairs", info)

    def test_without_main_the_build_fails_instead_of_guessing(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.0.0")
        code, _, stderr = stamp(self.repo, main="origin/main")
        self.assertNotEqual(code, 0)
        self.assertIn("fetch main", stderr)

    def test_a_build_number_that_is_not_a_number_is_refused(self):
        commit(self.repo, "one")
        git(self.repo, "tag", "v1.0.0")
        code, _, stderr = stamp(self.repo, "12a")
        self.assertNotEqual(code, 0)
        self.assertIn("build number", stderr)


class InfoPlistTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.repo = Path(self.scratch.name, "repo")
        self.repo.mkdir()
        git(self.repo, "init", "-q", "-b", "trunk")
        commit(self.repo, "one")
        git(self.repo, "tag", "v2.0.0")

    def tearDown(self):
        self.scratch.cleanup()

    def test_built_plist_carries_the_final_identity_icon_and_network_description(self):
        code, info, stderr = stamp(self.repo, "3")
        self.assertEqual(code, 0, stderr)
        self.assertEqual(info["CFBundleIdentifier"], "uk.oklabs.ok-player")
        self.assertEqual(info["CFBundleExecutable"], "ok-player")
        self.assertEqual(info["CFBundleIconFile"], ICON.name)
        self.assertEqual(info["LSMinimumSystemVersion"], "14.0")
        self.assertTrue(info["NSLocalNetworkUsageDescription"].strip())
        # Without it macOS refuses to announce the remote-control server.
        self.assertEqual(info["NSBonjourServices"], ["_okplayer._tcp"])
        self.assertEqual((info["CFBundleShortVersionString"], info["CFBundleVersion"]), ("2.0.0", "1.3"))

    def test_the_template_carries_no_document_types(self):
        template = plistlib.loads(TEMPLATE.read_bytes())
        self.assertNotIn("CFBundleDocumentTypes", template)
        self.assertNotIn("UTImportedTypeDeclarations", template)
        self.assertNotIn("CFBundleURLTypes", template)

    def test_the_generated_document_types_are_the_whole_of_both_keys(self):
        code, info, stderr = stamp(self.repo)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(info["CFBundleDocumentTypes"], DOCUMENT_TYPES["CFBundleDocumentTypes"])
        self.assertEqual(info["UTImportedTypeDeclarations"], DOCUMENT_TYPES["UTImportedTypeDeclarations"])
        self.assertEqual(info["CFBundleURLTypes"], DOCUMENT_TYPES["CFBundleURLTypes"])

    def test_stale_document_types_in_a_template_are_replaced_not_merged(self):
        stale = plistlib.loads(TEMPLATE.read_bytes())
        stale["CFBundleDocumentTypes"] = [{"CFBundleTypeName": "Old", "LSHandlerRank": "Alternate",
                                           "LSItemContentTypes": ["public.video"]}]
        stale["UTImportedTypeDeclarations"] = [{"UTTypeIdentifier": "com.example.old"}]
        stale["CFBundleURLTypes"] = [{"CFBundleURLSchemes": ["old-scheme"]}]
        template = Path(self.scratch.name, "Info.plist")
        template.write_bytes(plistlib.dumps(stale))
        code, info, stderr = stamp(self.repo, template=template)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(info["CFBundleDocumentTypes"], DOCUMENT_TYPES["CFBundleDocumentTypes"])
        self.assertEqual(info["UTImportedTypeDeclarations"], DOCUMENT_TYPES["UTImportedTypeDeclarations"])
        self.assertEqual(info["CFBundleURLTypes"], DOCUMENT_TYPES["CFBundleURLTypes"])

    def test_document_types_without_either_key_are_refused(self):
        for key in ("CFBundleDocumentTypes", "UTImportedTypeDeclarations", "CFBundleURLTypes"):
            partial = {name: value for name, value in DOCUMENT_TYPES.items() if name != key}
            code, info, stderr = stamp(self.repo, document_types=partial)
            self.assertNotEqual(code, 0, key)
            self.assertIsNone(info, key)
            self.assertIn(f"has no {key}", stderr)

    def test_document_types_with_other_keys_are_refused(self):
        code, _, stderr = stamp(self.repo, document_types={**DOCUMENT_TYPES, "CFBundleIdentifier": "x"})
        self.assertNotEqual(code, 0)
        self.assertIn("other than the document types: CFBundleIdentifier", stderr)


class IconTests(unittest.TestCase):
    def assert_iconset(self, data):
        elements = icon.read_icns(data)
        self.assertEqual([kind for kind, _ in elements], list(ICONSET))
        for kind, png in elements:
            self.assertEqual(icon.png_size(png), (ICONSET[kind], ICONSET[kind]), kind)

    def test_container_round_trips_and_states_each_length(self):
        pngs = [(kind, icon.PNG_SIGNATURE + bytes([index]) * index) for index, kind in enumerate(["ic11", "ic10"], 1)]
        data = icon.pack_icns(pngs)
        self.assertEqual(data[:4], b"icns")
        self.assertEqual(int.from_bytes(data[4:8], "big"), len(data))
        self.assertEqual(icon.read_icns(data), pngs)

    def test_container_refuses_data_that_is_not_png(self):
        with self.assertRaises(ValueError):
            icon.pack_icns([("ic10", b"not a png")])
        with self.assertRaises(ValueError):
            icon.read_icns(b"icns\x00\x00\x00\x09x")

    def test_checked_in_icon_holds_every_size_of_the_iconset(self):
        self.assert_iconset(ICON.read_bytes())

    def test_no_png_goes_into_the_small_1x_elements(self):
        self.assertNotIn("icp4", [kind for kind, _ in icon.ICNS_ELEMENTS])
        self.assertNotIn("icp5", [kind for kind, _ in icon.ICNS_ELEMENTS])

    @unittest.skipUnless(shutil.which("rsvg-convert"), "rsvg-convert (librsvg) is not installed")
    def test_generator_renders_every_size_from_the_about_mark(self):
        with tempfile.TemporaryDirectory() as scratch:
            output = Path(scratch, ICON.name)
            welcome = Path(scratch, "WelcomeIcon.png")
            result = subprocess.run([sys.executable, str(ICON_SCRIPT), str(output), str(welcome)],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_iconset(output.read_bytes())
            self.assertEqual(icon.png_size(welcome.read_bytes()), (96, 96))
            self.assertEqual(icon.png_size(ICON.with_name(welcome.name).read_bytes()), (96, 96))


if __name__ == "__main__":
    unittest.main()
