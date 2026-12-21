#!/usr/bin/env python3
"""#648: source text read at runtime, and C# test projects, are in scope."""
from pathlib import Path
import subprocess
import tempfile
import unittest

CHECK = Path(__file__).resolve().parents[1] / "check-source-grep-tests.py"
RUST = "rust/crates/demo/src/tests.rs"
CS = "tests/OkPlayer.Tests/ShapeTests.cs"


def scan(files: dict[str, str]) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / ".github").mkdir()
        (root / ".github/source-grep-test-allowlist.txt").write_text("# empty\n")
        for rel, text in files.items():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_text(text)
        return subprocess.run(
            ["python3", str(CHECK), "--root", str(root)], capture_output=True, text=True
        )


def rust(read: str) -> str:
    return (
        "#[test]\nfn t() {\n"
        f"    let source = {read};\n"
        '    assert!(source.contains("fn main"));\n}\n'
    )


class RuntimeReads(unittest.TestCase):
    def test_runtime_source_reads_are_reported(self):
        for read in (
            'std::fs::read_to_string("src/main.rs").unwrap()',
            'fs::read_to_string("src/main.rs").unwrap()',
            'std::fs::read_to_string(&Path::new("src/main.rs")).unwrap()',
            'String::from_utf8(std::fs::read("src/main.rs").unwrap()).unwrap()',
            'std::fs::read_to_string("Cargo.toml").unwrap()',
        ):
            with self.subTest(read):
                result = scan({RUST: rust(read)})
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("unlisted: 1", result.stdout)

    def test_a_runtime_read_of_a_data_file_is_a_fixture(self):
        result = scan({RUST: rust('std::fs::read_to_string("data/sample.srt").unwrap()')})
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("source-text-only tests found: 0", result.stdout)


CS_GREP = """\
public class ShapeTests {
  [Fact]
  public void ImplementationShape()
  {
    var source = File.ReadAllText("../../../src/OkPlayer.App/App.xaml.cs");
    Assert.Contains("ConfigureMica();", source);
  }
}
"""

CS_BEHAVIOUR = """\
public class ShapeTests {
  [Fact]
  public void ParsesTheFile()
  {
    var text = File.ReadAllText("../../../src/OkPlayer.App/App.xaml.cs");
    Assert.Equal(3, Parser.Parse(text).Count);
  }
  [Fact]
  public void ReadsAFixture()
  {
    var text = File.ReadAllText("Fixtures/sample.json");
    Assert.Contains("name", text);
  }
}
"""


class CSharpProjects(unittest.TestCase):
    def test_a_source_grep_in_a_csharp_test_is_reported(self):
        result = scan({CS: CS_GREP})
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("unlisted: 1", result.stdout)

    def test_behavioural_and_fixture_csharp_tests_are_not(self):
        result = scan({CS: CS_BEHAVIOUR})
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("source-text-only tests found: 0", result.stdout)


if __name__ == "__main__":
    unittest.main()
