#!/usr/bin/env python3
"""Both release workflows prove their boto3 before the long build, then publish with it."""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
CHECK = ROOT / "scripts/check-r2-publisher.py"
PYTHON = '"$RUNNER_TEMP/r2-publisher/bin/python"'
INSTALL = f"{PYTHON} -m pip install --quiet --disable-pip-version-check boto3==1.45.0"
VERIFY = f"{PYTHON} scripts/check-r2-publisher.py"

# A boto3 whose put_object knows only the parameters in KNOWN, as its service model would.
FAKE_BOTO3 = '''
import os
__version__ = "fake"
class Client:
    def generate_presigned_url(self, operation, Params):
        assert operation == "put_object"
        unknown = set(Params) - set(os.environ["KNOWN"].split())
        if unknown:
            raise ValueError(f"Unknown parameter in input: {unknown}")
        return "https://example.invalid"
def client(*args, **kwargs):
    return Client()
'''


def jobs(name):
    return yaml.safe_load((ROOT / ".forgejo/workflows" / name).read_text())["jobs"]


def commands(step):
    return [line.strip() for line in step.get("run", "").splitlines()]


def only(steps, wanted):
    """The index of the one step that runs a line containing the text."""
    index, = [i for i, step in enumerate(steps) if any(wanted in line for line in commands(step))]
    return index


class Workflows(unittest.TestCase):
    def assert_prepares(self, step):
        lines = commands(step)
        self.assertEqual(lines[0], "set -euo pipefail")
        self.assertNotIn("continue-on-error", step)
        order = [lines.index(line) for line in
                 ('/usr/bin/python3 -m venv "$RUNNER_TEMP/r2-publisher"', INSTALL, VERIFY)]
        self.assertEqual(order, sorted(order))

    def test_only_the_pinned_boto3_is_installed(self):
        for name in ("macos-pr-check.yml", "linux-appimage.yml"):
            with self.subTest(workflow=name):
                lines = [line for job in jobs(name).values() for step in job["steps"] for line in commands(step)
                         if "boto3" in line]
                self.assertTrue(lines)
                self.assertEqual(set(lines), {INSTALL})

    def test_macos_checks_the_publisher_before_publishing(self):
        workflow = jobs("macos-pr-check.yml")
        check, bridge, publish = (workflow[name] for name in ("publisher-check", "bridge", "publish-beta"))
        self.assertEqual(publish["needs"], ["publisher-check", "bridge"])
        self.assertEqual(check["runs-on"], publish["runs-on"])
        self.assertNotIn("continue-on-error", check)
        self.assertIn(check["if"], publish["if"])
        prepare = check["steps"][only(check["steps"], VERIFY)]
        self.assert_prepares(prepare)
        # The bridge job runs on the polling runner and carries no signing or publish steps.
        only(bridge["steps"], "mac-ci-bridge.py run")
        self.assertEqual([s for s in bridge["steps"] if "publish-macos-beta.py" in s.get("run", "")], [])
        # A new job is a new container: publish-beta prepares the same publisher again.
        again, upload = only(publish["steps"], VERIFY), only(publish["steps"], "scripts/publish-macos-beta.py")
        self.assertLess(again, upload)
        self.assertEqual(commands(publish["steps"][again]), commands(prepare))
        self.assertTrue(any(line.startswith(f"{PYTHON} scripts/publish-macos-beta.py ")
                            for line in commands(publish["steps"][upload])))

    def test_linux_checks_the_publisher_before_the_build_job(self):
        workflow = jobs("linux-appimage.yml")
        check, build, publish = (workflow[name] for name in ("publisher-check", "build", "publish"))
        self.assertEqual(build["needs"], "publisher-check")
        self.assertEqual(check["if"], build["if"])
        self.assertNotIn("continue-on-error", check)
        self.assertEqual(check["runs-on"], publish["runs-on"])
        prepare = check["steps"][only(check["steps"], VERIFY)]
        self.assert_prepares(prepare)
        # A new job is a new container: it prepares the same publisher again.
        again, upload = only(publish["steps"], VERIFY), only(publish["steps"], "linux-appimage.py publish-beta")
        self.assertLess(again, upload)
        self.assertEqual(commands(publish["steps"][again]), commands(prepare))
        calls = [line for line in commands(publish["steps"][upload]) if "scripts/linux-appimage.py" in line]
        self.assertEqual(len(calls), 2)
        for line in calls:
            self.assertTrue(line.startswith(f"{PYTHON} "), line)


class Publisher(unittest.TestCase):
    def check(self, known, module=FAKE_BOTO3):
        with tempfile.TemporaryDirectory(prefix="r2-publisher-") as temp:
            Path(temp, "boto3.py").write_text(module)
            env = {key: value for key, value in os.environ.items() if not key.startswith("R2_")}
            return subprocess.run([sys.executable, "-B", CHECK], capture_output=True, text=True,
                                  env={**env, "PYTHONPATH": temp, "KNOWN": known})

    def test_a_boto3_with_the_guard_passes_without_credentials(self):
        result = self.check("Bucket Key IfNoneMatch")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_boto3_without_the_guard_is_refused(self):
        result = self.check("Bucket Key")
        self.assertEqual(result.returncode, 1)
        self.assertRegex(result.stderr, "cannot publish immutable.*IfNoneMatch")

    def test_a_missing_boto3_is_refused(self):
        result = self.check("", "raise ImportError('No module named boto3')")
        self.assertEqual(result.returncode, 1)
        self.assertIn("No module named boto3", result.stderr)

    def test_immutable_objects_are_written_with_the_guard(self):
        spec = importlib.util.spec_from_file_location("linux_appimage", ROOT / "scripts/linux-appimage.py")
        appimage = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(appimage)
        sent = []

        class Client:
            def put_object(self, **parameters):
                sent.append(parameters)

        store = appimage.Store.__new__(appimage.Store)
        store.client = Client()
        store.read = lambda key: b"data"
        store.put("archive", b"data", immutable=True)
        store.put("channel", b"data")
        self.assertEqual([call.get("IfNoneMatch") for call in sent], ["*", None])


if __name__ == "__main__":
    unittest.main()
