#!/usr/bin/env python3
"""Behavioural tests for the AppImage archive, channel and managed installation."""

import fcntl
import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "linux-appimage.py"
SPEC = importlib.util.spec_from_file_location("linux_appimage", SCRIPT)
appimage = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(appimage)


class MemoryStore:
    def __init__(self):
        self.objects = {}
        self.writes = []
        self.interrupt_at = None

    def read(self, key, limit=None, missing=False):
        if missing:
            return self.objects.get(key)
        return self.objects[key]

    def put(self, key, data, immutable=False):
        if key == self.interrupt_at:
            raise OSError("Interrupted channel publication")
        if immutable and key in self.objects:
            raise AssertionError(f"Attempt to replace {key}")
        self.objects[key] = data
        self.writes.append(key)


class DigestSigner:
    def sign(self, data):
        return appimage.digest(data).encode()

    def verify(self, data, signature):
        if signature != self.sign(data):
            raise ValueError("Invalid test signature")


def fixture(seed):
    image = bytearray(bytes([seed]) * 2048)
    image[:4] = b"\x7fELF"
    image[8:11] = b"AI\x02"
    image[18:20] = b"\x3e\x00"
    return bytes(image)


class AppImageGateTests(unittest.TestCase):
    def test_gate_distro_selection(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            image = work / "test.AppImage"
            image.touch()
            runtime = work / "docker"
            runtime.write_text(
                '#!/usr/bin/env bash\n'
                'if [[ "$1" == info ]]; then exit 0; fi\n'
                '[[ "$1" == run ]] || exit 1\n'
                'echo "${@: -2:1}" >> "$RUNS"\n'
            )
            runtime.chmod(0o755)
            for selection, expected in (
                (" \t\n ", []),
                ("", []),
                ("unknown", []),
                ("debian unknown", []),
                (None, ["--inner", "--inner-ubuntu"]),
                ("ubuntu", ["--inner-ubuntu"]),
                ("ubuntu\ndebian", ["--inner-ubuntu", "--inner"]),
            ):
                with self.subTest(selection=selection):
                    runs = work / "runs"
                    runs.write_text("")
                    env = dict(os.environ, PATH=f"{work}:{os.environ['PATH']}", RUNS=str(runs))
                    env.pop("OKP_GATE_DISTROS", None)
                    if selection is not None:
                        env["OKP_GATE_DISTROS"] = selection
                    result = subprocess.run(
                        [SCRIPT.with_name("linux-appimage-release-gate.sh"), image, work / "out"],
                        env=env, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, 0 if expected else 2, result.stdout)
                    self.assertEqual(runs.read_text().splitlines(), expected)
                    self.assertEqual("Release gate PASSED" in result.stdout, bool(expected))

    def _run_launch_loop(self, script_body, runs=10):
        td = tempfile.TemporaryDirectory(prefix="okp-launch-loop-")
        self.addCleanup(td.cleanup)
        work = Path(td.name)
        smoke = work / "fake-smoke.sh"
        smoke.write_text("#!/usr/bin/env bash\nset -euo pipefail\n" + script_body)
        smoke.chmod(0o755)
        image = work / "test.AppImage"
        media = work / "launch.mkv"
        image.touch()
        media.touch()
        out = work / "out"
        calls = work / "calls.txt"
        calls.touch()
        env = dict(os.environ, CALLS=str(calls))
        result = subprocess.run(
            [
                SCRIPT.with_name("linux-appimage-release-gate.sh"),
                "--launch-loop-only",
                str(runs),
                str(smoke),
                str(image),
                str(media),
                str(out),
            ],
            env=env,
            capture_output=True,
            text=True,
        )
        return result, out, calls.read_text().splitlines()

    def test_launch_loop_all_ten_pass(self):
        result, out, calls = self._run_launch_loop(
            'evidence=$3\n'
            'mkdir -p "$evidence"\n'
            'echo "$(basename "$evidence")" >> "$CALLS"\n'
            'echo "Observed 10 warm-up and 50 steady-state video frames at distinct playback positions"\n'
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, [f"launch-{i}" for i in range(1, 11)])
        lines = (out / "summary.txt").read_text().splitlines()
        self.assertEqual(len(lines), 10)
        for i, line in enumerate(lines, 1):
            self.assertTrue(line.startswith(f"launch run={i} PASS "), line)
            self.assertNotIn("retried", line)
            self.assertNotIn(" FAIL", line)

    def test_launch_loop_single_transient_failure_retries_and_passes(self):
        result, out, calls = self._run_launch_loop(
            'evidence=$3\n'
            'name=$(basename "$evidence")\n'
            'mkdir -p "$evidence"\n'
            'count=$(grep -cx "$name" "$CALLS" || true)\n'
            'echo "$name" >> "$CALLS"\n'
            'if [[ "$name" == "launch-5" && "$count" == "0" ]]; then\n'
            '  echo "attempt1 marker" > "$evidence/marker.txt"\n'
            '  echo "Expected playback to advance by 1 s in 4 s, it advanced 0 ms"\n'
            '  exit 1\n'
            'fi\n'
            'echo "retry marker" > "$evidence/marker.txt"\n'
            'echo "Observed 11 warm-up and 52 steady-state video frames at distinct playback positions"\n'
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(calls), 11)
        self.assertEqual(calls.count("launch-5"), 2)
        lines = (out / "summary.txt").read_text().splitlines()
        self.assertEqual(len(lines), 10)
        verdicts = [line.split(" PASS", 1)[0] for line in lines]
        self.assertEqual(verdicts, [f"launch run={i}" for i in range(1, 11)])
        for line in lines:
            self.assertNotIn(" FAIL", line)
        run5_line = lines[4]
        self.assertIn("retried after attempt1 rc=1", run5_line)
        self.assertIn("Expected playback to advance by 1 s in 4 s, it advanced 0 ms", run5_line)
        self.assertIn("Observed 11 warm-up and 52 steady-state video frames", run5_line)
        self.assertIn(
            "Expected playback to advance by 1 s in 4 s, it advanced 0 ms",
            (out / "launch-5-attempt1.log").read_text(),
        )
        self.assertEqual((out / "launch-5-attempt1" / "marker.txt").read_text().strip(), "attempt1 marker")
        self.assertEqual((out / "launch-5" / "marker.txt").read_text().strip(), "retry marker")

    def test_launch_loop_single_transient_failure_sanitizes_uppercase_fail_in_summary(self):
        result, out, _ = self._run_launch_loop(
            'evidence=$3\n'
            'name=$(basename "$evidence")\n'
            'mkdir -p "$evidence"\n'
            'count=$(grep -cx "$name" "$CALLS" || true)\n'
            'echo "$name" >> "$CALLS"\n'
            'if [[ "$name" == "launch-2" && "$count" == "0" ]]; then\n'
            '  echo "FAIL transient stall"\n'
            '  exit 1\n'
            'fi\n'
            'echo "Observed 8 warm-up and 44 steady-state video frames"\n',
            runs=3,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        summary = (out / "summary.txt").read_text()
        self.assertNotIn(" FAIL", summary)
        self.assertIn("fail transient stall", summary)
        self.assertIn("FAIL transient stall", (out / "launch-2-attempt1.log").read_text())

    def test_launch_loop_single_failure_retry_fails_aborts_gate(self):
        result, out, calls = self._run_launch_loop(
            'evidence=$3\n'
            'name=$(basename "$evidence")\n'
            'mkdir -p "$evidence"\n'
            'count=$(grep -cx "$name" "$CALLS" || true)\n'
            'echo "$name" >> "$CALLS"\n'
            'if [[ "$name" == "launch-5" ]]; then\n'
            '  if [[ "$count" == "0" ]]; then\n'
            '    echo "attempt1 stall 0 ms"\n'
            '  else\n'
            '    echo "retry stall 0 ms"\n'
            '  fi\n'
            '  exit 1\n'
            'fi\n'
            'echo "Observed 10 warm-up and 50 steady-state video frames"\n'
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(calls, ["launch-1", "launch-2", "launch-3", "launch-4", "launch-5", "launch-5"])
        lines = (out / "summary.txt").read_text().splitlines()
        self.assertEqual(len(lines), 5)
        self.assertTrue(lines[-1].startswith("launch run=5 FAIL rc=1 "), lines[-1])
        self.assertIn("retry failed after attempt1 rc=1", lines[-1])
        self.assertIn("attempt1 stall 0 ms", lines[-1])
        self.assertIn("retry stall 0 ms", lines[-1])
        self.assertIn("attempt1 stall 0 ms", (out / "launch-5-attempt1.log").read_text())
        self.assertIn("retry stall 0 ms", (out / "launch-5.log").read_text())

    def test_launch_loop_two_distinct_failures_aborts_immediately(self):
        result, out, calls = self._run_launch_loop(
            'evidence=$3\n'
            'name=$(basename "$evidence")\n'
            'mkdir -p "$evidence"\n'
            'count=$(grep -cx "$name" "$CALLS" || true)\n'
            'echo "$name" >> "$CALLS"\n'
            'if [[ "$name" == "launch-2" && "$count" == "0" ]]; then\n'
            '  echo "first flake on run 2"\n'
            '  exit 1\n'
            'fi\n'
            'if [[ "$name" == "launch-5" ]]; then\n'
            '  echo "second flake on run 5"\n'
            '  exit 1\n'
            'fi\n'
            'echo "Observed 10 warm-up and 50 steady-state video frames"\n'
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        # Run 2 is retried once and passes; run 5 fails immediately without retry; runs 6..10 do not run.
        self.assertEqual(calls, ["launch-1", "launch-2", "launch-2", "launch-3", "launch-4", "launch-5"])
        lines = (out / "summary.txt").read_text().splitlines()
        self.assertEqual(len(lines), 5)
        self.assertTrue(lines[1].startswith("launch run=2 PASS (retried after attempt1 rc=1"), lines[1])
        self.assertTrue(lines[4].startswith("launch run=5 FAIL rc=1 "), lines[4])
        self.assertIn("aborting: >=2 launch runs failed", lines[4])
        self.assertIn("second flake on run 5", lines[4])
        self.assertFalse((out / "launch-5-attempt1.log").exists())


class PortablePackageOwnershipTests(unittest.TestCase):
    def test_container_lane_pre_creates_workspace_parents_before_run(self):
        script = SCRIPT.with_name("build-linux-portable-package.sh")
        text = script.read_text(encoding="utf-8")
        prepare = 'mkdir -p "$ROOT/artifacts" "$ROOT/rust/target"'
        run = '"$CONTAINER_RUNTIME" run'
        self.assertIn(prepare, text, "host must own artifacts/ and rust/target/ before bind-mount (#1262)")
        self.assertLess(
            text.index(prepare),
            text.index(run),
            "parent dirs must exist on the host before container run (#1262)",
        )


class AppImageBuildTests(unittest.TestCase):
    def test_build_handoff_binds_image_to_first_parent_source(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            source = work / "source"
            source.mkdir()
            output = work / "output"

            def git(*arguments):
                return subprocess.check_output(
                    ["git", "-C", source, *arguments], text=True
                ).strip()

            git("init", "--quiet", "--initial-branch=main")
            git("config", "user.name", "AppImage test")
            git("config", "user.email", "appimage@example.invalid")
            git("commit", "--quiet", "--allow-empty", "-m", "Root")
            git("switch", "--quiet", "-c", "side")
            git("commit", "--quiet", "--allow-empty", "-m", "Side")
            git("switch", "--quiet", "main")
            git("merge", "--quiet", "--no-ff", "-m", "Merge side", "side")

            scripts = source / "scripts"
            scripts.mkdir()
            builder = scripts / "build-linux-portable-package.sh"
            builder.write_text(
                '#!/usr/bin/env bash\n'
                'set -eu\n'
                '[[ "$#" == 2 && "$1" == appimage ]]\n'
                'cd "$(dirname "$0")/.."\n'
                'mkdir -p artifacts/linux/velopack\n'
                'printf "%s" "$2" >"artifacts/linux/velopack/OK-Player-$2-x86_64.AppImage"\n'
            )
            builder.chmod(0o755)
            subprocess.run(
                [SCRIPT.with_name("build-linux-appimage.sh"), source, output], check=True
            )
            version = "0.11.0-beta.0.2"
            image = output / f"OK-Player-{version}-x86_64.AppImage"
            self.assertEqual(image.read_text(), version)
            self.assertTrue(image.stat().st_mode & 0o100)
            self.assertEqual((output / "source.txt").read_text().strip(), git("rev-parse", "HEAD"))
            self.assertEqual((output / "build.txt").read_text().strip(), "2")
            self.assertEqual(
                (output / "SHA256SUMS").read_text().split(),
                [appimage.digest(image.read_bytes()), image.name],
            )


class AppImageTests(unittest.TestCase):
    def setUp(self):
        self.data = fixture(1)
        self.metadata = appimage.identity("1" * 40, 11, self.data)
        self.store = MemoryStore()
        self.signer = DigestSigner()

    def archive(self):
        return appimage.publish_archive(self.store, self.metadata, self.data,
                                        self.signer.sign, self.signer)

    def test_archive_is_immutable_and_retry_reuses_exact_bytes(self):
        release = self.archive()
        first_write_count = len(self.store.writes)
        self.assertEqual(self.archive(), release)
        self.assertEqual(len(self.store.writes), first_write_count)
        other = fixture(2)
        with self.assertRaisesRegex(ValueError, "Conflicting immutable"):
            appimage.publish_archive(self.store, appimage.identity("1" * 40, 11, other), other,
                                     self.signer.sign, self.signer)
        self.assertEqual(len(self.store.writes), first_write_count)

    def test_promoted_channel_points_at_the_same_signed_image(self):
        beta = self.archive()
        stable = {**beta, "channel": "stable"}
        appimage.publish_channel(self.store, stable, self.signer.sign, self.signer)
        pointer = f"{appimage.PREFIX}/stable/latest.json"
        self.assertEqual(self.store.writes[-2:], [f"{pointer}.sig", pointer])
        fetched = appimage.read_channel(self.store.read, "stable", self.signer)
        self.assertEqual(appimage.payload(self.store.read, fetched, "stable", self.signer), self.data)
        older = appimage.descriptor(appimage.identity("2" * 40, 10, fixture(2)), "stable")
        with self.assertRaisesRegex(ValueError, "backwards"):
            appimage.publish_channel(self.store, older, self.signer.sign, self.signer)
        self.assertEqual(appimage.read_channel(self.store.read, "stable", self.signer), fetched)

    def test_mac_prefix_orders_dotted_builds_and_retains_the_latest_pointer(self):
        prefix = "ok-player/macos"
        old = {"channel": "beta", "build": "10.9"}
        new = {"channel": "beta", "build": "10.10"}

        def order(value):
            return tuple(map(int, value.split(".")))

        for release in (old, new):
            appimage.publish_channel(self.store, release, self.signer.sign, self.signer,
                                     prefix=prefix, order=order)
        pointer = f"{prefix}/beta/latest.json"
        actual = self.store.read(pointer)
        self.assertEqual(actual, appimage.encode(new))
        sig_key = appimage.channel_signature_key("beta", actual, prefix)
        self.signer.verify(actual, self.store.read(sig_key))
        with self.assertRaisesRegex(ValueError, "backwards"):
            appimage.publish_channel(self.store, old, self.signer.sign, self.signer,
                                     prefix=prefix, order=order)
        self.assertEqual(self.store.read(pointer), actual)

    def test_current_channel_stays_verifiable_when_publication_is_interrupted(self):
        current = self.archive()
        appimage.publish_channel(self.store, current, self.signer.sign, self.signer)
        next_data = fixture(2)
        next_meta = appimage.identity("2" * 40, 12, next_data)
        newer = appimage.publish_archive(self.store, next_meta, next_data, self.signer.sign, self.signer)
        self.store.interrupt_at = appimage.channel_key("beta")
        with self.assertRaisesRegex(OSError, "Interrupted channel publication"):
            appimage.publish_channel(self.store, newer, self.signer.sign, self.signer)
        self.assertEqual(appimage.read_channel(self.store.read, "beta", self.signer), current)
        self.store.interrupt_at = None
        appimage.publish_channel(self.store, newer, self.signer.sign, self.signer)
        self.assertEqual(appimage.read_channel(self.store.read, "beta", self.signer), newer)

    def test_payload_and_descriptors_fail_closed_on_tampering(self):
        beta = self.archive()
        release_path = f"{appimage.archive(beta['build'])}/release.json"
        self.store.objects[release_path] += b" "
        with self.assertRaisesRegex(ValueError, "signature"):
            appimage.read_signed(self.store.read, release_path, self.signer)
        with self.assertRaisesRegex(ValueError, "descriptor and provenance"):
            appimage.payload(self.store.read, {**beta, "key": "somewhere-else"}, "beta", self.signer)
        self.store.objects[beta["key"]] = fixture(2)
        with self.assertRaisesRegex(ValueError, "bytes and provenance"):
            appimage.payload(self.store.read, beta, "beta", self.signer)

    def test_install_serializes_with_launch_and_preserves_rollback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            managed = root / "OK-Player.AppImage"
            appimage.install(self.data, self.metadata, root)
            original = managed.resolve()
            newer_data = fixture(2)
            newer = appimage.identity("2" * 40, 12, newer_data)
            with (root / ".appimage.lock").open("a") as launcher:
                fcntl.flock(launcher, fcntl.LOCK_SH)
                with self.assertRaisesRegex(ValueError, "Close OK Player"):
                    appimage.install(newer_data, newer, root)
            self.assertEqual(managed.resolve(), original)
            appimage.install(newer_data, newer, root)
            appimage.install(self.data, self.metadata, root)
            self.assertEqual(managed.read_bytes(), newer_data)
            self.assertEqual(original.read_bytes(), self.data)


if __name__ == "__main__":
    unittest.main()
