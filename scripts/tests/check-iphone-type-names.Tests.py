#!/usr/bin/env python3
"""check-iphone-type-names.py against small projects."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "check-iphone-type-names.py"
PROJECT = """\
name: Remote
targets:
  OKPlayerRemote:
    type: application
    sources:
      - path: App
        excludes: ["Info.plist"]
      - Generated/Palette.swift
      # The session of the other app.
      - ../tvos/Session/Playback.swift
    dependencies:
      - package: RemoteKit
  OKPlayerRemoteUITests:
    sources:
      - path: UITests
"""


class TypeNames(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.write("ios/project.yml", PROJECT)
        self.write("ios/App/View.swift", "struct HomeView {}\n")
        self.write("tvos/Session/Playback.swift", "struct Opening {}\n")
        self.write("ios/RemoteKit/Opener.swift", "public enum Opener {}\n")

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")

    def check(self):
        return subprocess.run([sys.executable, "-B", SCRIPT, "--root", self.root], text=True, capture_output=True)

    def test_different_names_pass(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_file_of_the_other_app_counts(self):
        self.write("ios/RemoteKit/Opener.swift", "import Foundation\n\n/* One\n   two */\npublic enum Opening {}\n")
        result = self.check()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("Playback.swift:1: Opening hides", result.stdout)
        self.assertIn("Opener.swift:5.", result.stdout)

    def test_every_kind_of_type_counts(self):
        for line in ("final class Opener {}", "@MainActor final class Opener {}", "private struct Opener {}", "actor Opener {}",
                     "@available(iOS 17, *) enum Opener {}", "protocol Opener {}", "typealias Opener = Int", "indirect enum Opener {}"):
            with self.subTest(line):
                self.write("ios/App/Sub/Other.swift", line + "\n")
                self.assertEqual(self.check().returncode, 1)

    def test_what_hides_nothing_passes(self):
        for line in ("extension Opener {}", "struct View {\n    enum Opener {}\n}", "// struct Opener {}", "/*\nstruct Opener {}\n*/",
                     "struct OpenerView {}", "let text = 1 // enum Opener"):
            with self.subTest(line):
                self.write("ios/App/Other.swift", line + "\n")
                self.assertEqual(self.check().returncode, 0)

    def test_a_type_that_the_app_cannot_see_passes(self):
        self.write("ios/RemoteKit/Inner.swift", "struct HomeView {}\nprivate enum Opening {}\n")
        self.assertEqual(self.check().returncode, 0)

    def test_files_outside_the_app_do_not_count(self):
        self.write("ios/UITests/Opener.swift", "struct Opener {}\n")
        self.write("tvos/Session/Other.swift", "struct Opener {}\n")
        self.assertEqual(self.check().returncode, 0)

    def test_it_is_never_green_without_reading_anything(self):
        for path in ("tvos/Session/Playback.swift", "ios/RemoteKit/Opener.swift"):
            with self.subTest(path):
                text = (self.root / path).read_text(encoding="utf-8")
                (self.root / path).unlink()
                self.assertEqual(self.check().returncode, 2)
                self.write(path, text)
        self.write("ios/project.yml", PROJECT.replace("  OKPlayerRemote:", "  Renamed:"))
        self.assertEqual(self.check().returncode, 2)


if __name__ == "__main__":
    unittest.main()
