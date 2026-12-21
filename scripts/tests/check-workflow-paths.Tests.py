#!/usr/bin/env python3
"""Exercise the gate against isolated workflow and script fixtures."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CHECK = Path(__file__).resolve().parents[1] / "check-workflow-paths.py"


class WorkflowPaths(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def write(self, file, body):
        path = self.root / file
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text(body)

    def run_gate(self, trigger, script, *, provider=".github"):
        self.write(f"{provider}/workflows/build.yml", f"""on:
{trigger}
jobs:
  build:
    steps:
      - run: |
          {script}
""")
        return subprocess.run([sys.executable, str(CHECK), "--root", str(self.root)],
                              text=True, capture_output=True, check=False)

    def test_transitive_source_and_direct_invocation(self):
        self.write("scripts/start.sh", 'ROOT="$(cd "$(dirname "$0")/.." && pwd)"\n'
                                       '"$ROOT/scripts/sub/run.sh" arg\n')
        self.write("scripts/sub/run.sh", '. "$(dirname "$0")/shared.sh"\n')
        self.write("scripts/sub/shared.sh", 'source scripts/start.sh\n')
        result = self.run_gate("  pull_request:\n    paths: ['scripts/*.sh', 'scripts/sub/run.sh']",
                               'bash ./scripts/start.sh', provider=".forgejo")
        self.assertEqual(result.returncode, 1)
        self.assertIn(".forgejo/workflows/build.yml pull_request.paths misses scripts/sub/shared.sh", result.stderr)
        self.assertIn("scripts/start.sh -> scripts/sub/run.sh -> scripts/sub/shared.sh", result.stderr)
        result = self.run_gate("  pull_request:\n    paths: ['scripts/**']", "./scripts/start.sh", provider=".forgejo")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_push_has_its_own_filter_and_last_matching_pattern_wins(self):
        self.write("scripts/build.sh", 'source "$(cd -- "$(dirname -- "$0")" && pwd)/version.sh"')
        self.write("scripts/version.sh", "true")
        trigger = "  pull_request:\n    paths: ['**']\n  push:\n    paths: ['scripts/**', '!scripts/version.sh'{}]"
        result = self.run_gate(trigger.format(""), "env CI=1 bash -eu scripts/build.sh")
        self.assertEqual(result.returncode, 1)
        self.assertIn("push.paths misses scripts/version.sh", result.stderr)
        self.assertNotIn("pull_request", result.stderr)
        result = self.run_gate(trigger.format(", 'scripts/ver*.sh'"), "bash scripts/build.sh")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_ignores_documents_unreachable_helpers_and_unfiltered_workflows(self):
        self.write("scripts/unrelated.sh", "source scripts/helper.sh")
        self.write("scripts/helper.sh", "exit 1")
        self.write("scripts/run.sh", "echo ./scripts/helper.sh\n# source scripts/helper.sh")
        result = self.run_gate("  push:\n    paths: [scripts/run.sh]", "./scripts/run.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        result = self.run_gate("  push:\n    branches: [main]", "bash scripts/unrelated.sh")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_working_directory_and_paths_ignore(self):
        self.write("scripts/build.sh", "source ./library.sh")
        self.write("scripts/library.sh", "true")
        result = self.run_gate("  push:\n    paths-ignore: ['scripts/lib*.sh']\n"
                               "defaults:\n  run:\n    working-directory: scripts", "bash build.sh")
        self.assertEqual(result.returncode, 1)
        self.assertIn("push.paths-ignore misses scripts/library.sh", result.stderr)

    def test_workflow_calls_helper_via_shell_variable(self):
        self.write("scripts/run.sh", 'helper="$root/scripts/check.py"\npython3 "$helper"')
        self.write("scripts/check.py", 'raise RuntimeError("must not execute code from the checkout")')
        result = self.run_gate("  push:\n    paths: [scripts/run.sh]", "./scripts/run.sh")
        self.assertEqual(result.returncode, 1)
        self.assertIn("scripts/run.sh -> scripts/check.py", result.stderr)


if __name__ == "__main__":
    unittest.main()
