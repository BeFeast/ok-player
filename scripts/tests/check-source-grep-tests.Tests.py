#!/usr/bin/env python3
"""Exercise scripts/check-source-grep-tests.py on throwaway fixture workspaces.

Covers:
  * #640: one assertion that calls something unrelated to the subject (the
    standard library on literals) must not clear a test made of source greps,
    while assertions that drive production functions with literal arguments
    still count.
  * #641: a source grep hidden inside a same-file neutral-named helper is still
    detected as an inspection, while same-file helpers that drive production
    code or parse a fixture remain accepted.
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

CHECK = Path(__file__).resolve().parents[1] / "check-source-grep-tests.py"
TESTS_RS = "rust/crates/demo/src/tests.rs"
ALLOWLIST = ".github/source-grep-test-allowlist.txt"
NAME = "renderer_environment_is_selected_before_gtk_initialization"

GREPS = """\
    assert!(source.contains("configure_linux_renderer_environment();"));
    assert!(source.contains("VelopackApp::build()"));
    assert!(source.contains("gtk::init()"));
"""


def grep_test(extra: str, name: str = NAME) -> str:
    return (
        f"#[test]\nfn {name}() {{\n"
        '    let source = include_str!("main.rs");\n'
        f"{extra}{GREPS}}}\n"
    )


def run(root: Path, *extra: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["python3", str(CHECK), "--root", str(root), *extra],
        capture_output=True,
        text=True,
    )


class Workspace:
    def __init__(self) -> None:
        self._dir = tempfile.TemporaryDirectory()
        self.root = Path(self._dir.name)
        (self.root / TESTS_RS).parent.mkdir(parents=True)
        (self.root / ALLOWLIST).parent.mkdir(parents=True)
        self.write(grep_test(""), "")

    def write(self, tests: str, allowlist: str) -> None:
        (self.root / TESTS_RS).write_text(tests)
        (self.root / ALLOWLIST).write_text(allowlist)

    def close(self) -> None:
        self._dir.cleanup()


class JunkCallsDoNotLaunderGreps(unittest.TestCase):
    """RED before #640: each of these exited 0 with the test cleared."""

    JUNK = {
        "issue reproduction": "    assert_eq!(Some(1).unwrap(), 1);\n",
        "prelude constructor": "    assert!(Ok::<i32, ()>(1).is_ok());\n",
        "box constructor": "    assert_eq!(*Box::new(1), 1);\n",
        "primitive path call": "    assert_eq!(i32::max(1, 2), 2);\n",
        "method on a number": "    assert_eq!(1.max(2), 2);\n",
        "method on a string literal": '    assert_eq!("a".to_uppercase(), "A");\n',
        "std path call": "    assert!(std::env::current_dir().is_ok());\n",
        "method on a literal local": "    let n = 1;\n    assert_eq!(n.max(2), 2);\n",
        "string from": '    assert_eq!(String::from("a"), "a");\n',
    }

    def test_each_junk_call_leaves_the_test_reported(self):
        for label, junk in self.JUNK.items():
            with self.subTest(label):
                ws = Workspace()
                try:
                    ws.write(grep_test(junk), "# empty\n")
                    result = run(ws.root)
                    self.assertEqual(result.returncode, 1, result.stdout)
                    self.assertIn(NAME, result.stdout)
                    self.assertIn("unlisted: 1", result.stdout)
                finally:
                    ws.close()


class ProductionCallsStillCount(unittest.TestCase):
    """Behavioural assertions that bind nothing must stay accepted."""

    REAL = {
        "free function with literal args":
            '    assert_eq!(subtitle_style_label("Contrast"), "High contrast");\n',
        "second free function": '    assert_eq!(format_scale(1.4), "140%");\n',
        "registry chain":
            "    assert_eq!(player_command_registry().iter()"
            '.filter(|c| c.id == "media-info").count(), 1);\n',
        "method on a workspace path": '    assert_eq!(Mode::Compact.label(), "Compact");\n',
        "workspace constructor": "    assert!(Player::new().is_idle());\n",
        "bound call result": "    let cues = parse_srt(\"x\");\n    assert_eq!(cues.len(), 0);\n",
    }

    def test_each_production_call_clears_the_test(self):
        for label, real in self.REAL.items():
            with self.subTest(label):
                ws = Workspace()
                try:
                    ws.write(grep_test(real), "# empty\n")
                    result = run(ws.root)
                    self.assertEqual(result.returncode, 0, result.stdout)
                    self.assertIn("source-text-only tests found: 0", result.stdout)
                finally:
                    ws.close()


class RenameLaunderAndDropLedgerLine(unittest.TestCase):
    """The scenario from the #640 comments: rename an allowlisted test, add one
    junk call, delete its ledger line. Before the fix this exited 0."""

    def git(self, root: Path, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(root), *args],
            check=True, capture_output=True, text=True,
        ).stdout.strip()

    def test_the_renamed_test_is_an_unlisted_offender(self):
        ws = Workspace()
        try:
            self.git(ws.root, "init", "-q")
            self.git(ws.root, "config", "user.email", "gate@example.invalid")
            self.git(ws.root, "config", "user.name", "gate")
            ws.write(grep_test("", "old_name"), f"{TESTS_RS}::old_name\n")
            self.git(ws.root, "add", "-A")
            self.git(ws.root, "commit", "-qm", "base")
            base = self.git(ws.root, "rev-parse", "HEAD")
            ws.write(
                grep_test("    assert_eq!(Some(1).unwrap(), 1);\n", "new_name"),
                "",
            )
            result = run(ws.root, "--base-ref", base, "--require-base-ref")
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(f"`new_name` has", result.stdout)
        finally:
            ws.close()


class NeutralHelperDoesNotHideGreps(unittest.TestCase):
    """RED before #641: a grep moved into a same-file neutral-named helper
    exited 0 with the test cleared."""

    CASES = {
        "issue reproduction": (
            'fn implements_expected_startup(source: &str) -> bool {\n'
            '    source.contains("configure_linux_renderer_environment();")\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    assert!(implements_expected_startup(source));\n'
            '}\n'
        ),
        "inline include_str passed to neutral helper": (
            'fn implements_expected_startup(source: &str) -> bool {\n'
            '    source.contains("configure_linux_renderer_environment();")\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    assert!(implements_expected_startup(include_str!("main.rs")));\n'
            '}\n'
        ),
        "neutral helper result bound to local before assert": (
            'fn implements_expected_startup(source: &str) -> bool {\n'
            '    source.contains("configure_linux_renderer_environment();")\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    let ok = implements_expected_startup(source);\n'
            '    assert!(ok);\n'
            '}\n'
        ),
        "neutral section-extracting helper": (
            'fn startup_section(source: &str) -> &str {\n'
            '    let (_, rest) = source.split_once("fn main").unwrap();\n'
            '    rest\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    let section = startup_section(source);\n'
            '    assert!(section.contains("configure_linux_renderer_environment();"));\n'
            '}\n'
        ),
        "two-hop neutral helper": (
            'fn has_snippet(text: &str, needle: &str) -> bool {\n'
            '    text.contains(needle)\n'
            '}\n\n'
            'fn implements_expected_startup(source: &str) -> bool {\n'
            '    has_snippet(source, "configure_linux_renderer_environment();")\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    assert!(implements_expected_startup(source));\n'
            '}\n'
        ),
        "ordered find and unwrap helper": (
            'fn ordered_startup(source: &str) -> bool {\n'
            '    let renderer = source.find("configure_linux_renderer_environment();").unwrap();\n'
            '    let gtk = source.find("VelopackApp::build()").unwrap();\n'
            '    renderer < gtk\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    assert!(ordered_startup(source));\n'
            '}\n'
        ),
        "nested helper inside test body": (
            f'#[test]\nfn {NAME}() {{\n'
            '    fn implements_expected_startup(source: &str) -> bool {\n'
            '        source.contains("configure_linux_renderer_environment();")\n'
            '    }\n'
            '    let source = include_str!("main.rs");\n'
            '    assert!(implements_expected_startup(source));\n'
            '}\n'
        ),
        "neutral grep helper called on literal beside real grep": (
            'fn has_marker(text: &str) -> bool {\n'
            '    text.contains("ok")\n'
            '}\n\n'
            f'#[test]\nfn {NAME}() {{\n'
            '    let source = include_str!("main.rs");\n'
            '    assert!(has_marker("ok"));\n'
            '    assert!(source.contains("configure_linux_renderer_environment();"));\n'
            '}\n'
        ),
    }

    def test_each_neutral_helper_leaves_the_test_reported(self):
        for label, fixture in self.CASES.items():
            with self.subTest(label):
                ws = Workspace()
                try:
                    ws.write(fixture, "# empty\n")
                    result = run(ws.root)
                    self.assertEqual(result.returncode, 1, result.stdout)
                    self.assertIn(NAME, result.stdout)
                    self.assertIn("unlisted: 1", result.stdout)
                finally:
                    ws.close()


class RealSameFileHelpersStayAccepted(unittest.TestCase):
    """Negative controls for #641: same-file helpers that parse a fixture or
    drive production code must never be flagged."""

    REAL = {
        "helper trims and calls production parser": (
            'fn parse_and_count(source: &str) -> usize {\n'
            '    parse_srt(source.trim()).len()\n'
            '}\n\n'
            '#[test]\nfn parses_a_three_cue_subtitle_file() {\n'
            '    let sample = include_str!("../fixtures/three-cues.srt");\n'
            '    assert_eq!(parse_and_count(sample), 3);\n'
            '}\n'
        ),
        "helper parses via receiver FromStr": (
            'fn parse_config(source: &str) -> AppConfig {\n'
            '    source.trim().parse::<AppConfig>().expect("valid config")\n'
            '}\n\n'
            '#[test]\nfn parses_the_sample_configuration() {\n'
            '    let sample = include_str!("../fixtures/config.toml");\n'
            '    let cfg = parse_config(sample);\n'
            '    assert_eq!(cfg.mode, Mode::Compact);\n'
            '}\n'
        ),
        "helper constructs domain struct from fixture": (
            'fn parse_pair(source: &str) -> Pair {\n'
            '    let (k, v) = source.split_once("=").unwrap();\n'
            '    Pair { key: k.trim().to_string(), value: v.trim().to_string() }\n'
            '}\n\n'
            '#[test]\nfn parses_a_key_value_fixture() {\n'
            '    let sample = include_str!("../fixtures/pair.env");\n'
            '    assert_eq!(parse_pair(sample).key, "mode");\n'
            '}\n'
        ),
        "receiver parse directly in test": (
            '#[test]\nfn parses_the_sample_configuration() {\n'
            '    let sample = include_str!("../fixtures/config.toml");\n'
            '    let config: AppConfig = sample.parse().expect("sample should parse");\n'
            '    assert_eq!(config.mode, Mode::Compact);\n'
            '}\n'
        ),
        "helper that parses a fixture and returns a value": (
            'fn sample_cues() -> Vec<Cue> {\n'
            '    parse_srt(include_str!("../fixtures/three-cues.srt")).expect("sample should parse")\n'
            '}\n\n'
            '#[test]\nfn parses_a_three_cue_subtitle_file() {\n'
            '    let cues = sample_cues();\n'
            '    assert_eq!(cues.len(), 3);\n'
            '}\n'
        ),
    }

    def test_each_real_helper_stays_unflagged(self):
        for label, fixture in self.REAL.items():
            with self.subTest(label):
                ws = Workspace()
                try:
                    ws.write(fixture, "# empty\n")
                    result = run(ws.root)
                    self.assertEqual(result.returncode, 0, result.stdout)
                    self.assertIn("source-text-only tests found: 0", result.stdout)
                finally:
                    ws.close()


if __name__ == "__main__":
    unittest.main()
