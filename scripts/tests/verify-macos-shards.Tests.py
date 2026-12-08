#!/usr/bin/env python3
"""Tests for sharded macOS 2x verification planning, execution, and aggregation."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "verify-macos-shards.py"
spec = importlib.util.spec_from_file_location("verify_macos_shards", SCRIPT)
shards_mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = shards_mod
spec.loader.exec_module(shards_mod)

SHA = "a" * 40


def make_fake_repo(base, scenarios, controls, updates_id="updates-status"):
    """Create a minimal repo layout with verification JSONs and a local verifier module."""
    verify_dir = base / "macos" / "verification"
    verify_dir.mkdir(parents=True, exist_ok=True)
    for name in scenarios:
        (verify_dir / f"{name}.json").write_text(
            json.dumps({"schema_version": 1, "id": name}) + "\n", encoding="utf-8"
        )
    scripts_dir = base / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    (scripts_dir / "verify-macos-local.py").write_text(
        f"CONTROLS = {controls!r}\nUPDATES = {updates_id!r}\n",
        encoding="utf-8",
    )
    return base


def make_fake_verifier(path, fail_tasks=()):
    """Write a stub scripts/verify executable that produces realistic verdicts, screenshots, and logs."""
    script = f"""#!/usr/bin/env python3
import argparse, json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("scenario")
parser.add_argument("--source-sha", required=True)
parser.add_argument("--zip", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--negative-control", action="store_true")
args = parser.parse_args()

fail_tasks = set({list(fail_tasks)!r})
task_id = f"{{args.scenario}}-negative" if args.negative_control else args.scenario
args.output.mkdir(parents=True, exist_ok=True)

for theme in ("light", "dark"):
    theme_dir = args.output / theme
    theme_dir.mkdir(parents=True, exist_ok=True)
    (theme_dir / "checkpoint.png").write_bytes(b"PNG" + task_id.encode() + theme.encode())
    (theme_dir / "app.log").write_text(f"app log for {{task_id}} {{theme}}\\n", encoding="utf-8")

if task_id in fail_tasks:
    status = "error"
    exit_code = 2
elif args.negative_control and args.scenario != "updates-status":
    status = "failed"
    exit_code = 1
else:
    status = "passed"
    exit_code = 0

verdict = {{
    "schema_version": 1,
    "scenario": args.scenario,
    "source_sha": args.source_sha,
    "control": "stub_control" if args.negative_control else "none",
    "status": status,
}}
(args.output / "result.json").write_text(json.dumps(verdict, indent=2) + "\\n", encoding="utf-8")
print(f"{{status}}: {{args.output / 'result.json'}}")
raise SystemExit(exit_code)
"""
    path.write_text(script, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def make_fake_build_dir(build_dir, source_sha=SHA):
    build_dir.mkdir(parents=True, exist_ok=True)
    archive_bytes = b"fake-macos-app-zip-bytes"
    (build_dir / "ok-player-macos-arm64.zip").write_bytes(archive_bytes)
    digest = hashlib.sha256(archive_bytes).hexdigest()
    (build_dir / "SHA256SUMS.txt").write_text(f"{digest}  ok-player-macos-arm64.zip\n", encoding="utf-8")
    (build_dir / "source-sha.txt").write_text(source_sha + "\n", encoding="utf-8")
    (build_dir / "version.txt").write_text("0.11.0 (1.42)\n", encoding="utf-8")
    (build_dir / "signing.txt").write_text("mode=ad-hoc\n", encoding="utf-8")
    (build_dir / "tests.log").write_text("rust tests ok\n", encoding="utf-8")
    (build_dir / "swift-test.log").write_text("swift tests ok\n", encoding="utf-8")
    snaps = build_dir / "snapshots"
    snaps.mkdir(parents=True, exist_ok=True)
    (snaps / "window-light.png").write_bytes(b"PNG-window-light")
    return digest


class DiscoveryAndShardingTests(unittest.TestCase):
    def test_discovers_every_repo_scenario_and_negative_control(self):
        tasks = shards_mod.discover_tasks(ROOT)
        verifier = shards_mod.load_local_verifier(ROOT)
        repo_scenarios = sorted(p.stem for p in (ROOT / "macos" / "verification").glob("*.json")
                                if json.loads(p.read_text()).get("hosted_suite", True))
        self.assertNotIn("playback-cadence", repo_scenarios, "on-request scenarios stay out of the suite")
        positives = [t for t in tasks if not t.negative_control]
        negatives = [t for t in tasks if t.negative_control]

        self.assertEqual([t.scenario for t in positives], repo_scenarios)
        self.assertEqual([t.scenario for t in negatives], sorted(verifier.CONTROLS))
        self.assertEqual(len(tasks), len(repo_scenarios) + len(verifier.CONTROLS))
        for task in positives:
            self.assertEqual(task.expected_exit, 0)
            self.assertEqual(task.output_name, task.scenario)
        for task in negatives:
            expected = 0 if task.scenario == verifier.UPDATES else 1
            self.assertEqual(task.expected_exit, expected, task.task_id)
            self.assertEqual(task.output_name, f"{task.scenario}-negative")

    def test_orphan_control_without_json_is_rejected(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo = make_fake_repo(
                Path(scratch),
                scenarios=["alpha"],
                controls={"alpha": "ctrl_a", "ghost": "ctrl_ghost"},
            )
            with self.assertRaisesRegex(ValueError, "ghost"):
                shards_mod.discover_tasks(repo)

    def test_plan_shards_is_deterministic_balanced_and_complete(self):
        tasks = shards_mod.discover_tasks(ROOT)
        first = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        second = shards_mod.plan_shards(tasks, shards_mod.DEFAULT_SHARD_COUNT)
        self.assertEqual(first, second)
        self.assertEqual(len(first), shards_mod.DEFAULT_SHARD_COUNT)

        flattened = [task.task_id for bucket in first for task in bucket]
        self.assertEqual(len(flattened), len(tasks))
        self.assertEqual(set(flattened), {task.task_id for task in tasks})

        totals = [sum(task.estimated_seconds for task in bucket) for bucket in first]
        ideal = sum(totals) / len(totals)
        # LPT packing on 84 tasks should keep every shard within 15s of the ideal average.
        self.assertLessEqual(max(totals) - min(totals), 15.0, totals)
        self.assertLess(max(totals), ideal + 15.0, totals)

    def test_validate_shard_plan_fails_if_a_scenario_is_dropped(self):
        tasks = shards_mod.discover_tasks(ROOT)
        shards = shards_mod.plan_shards(tasks, 4)
        dropped = shards[0][0]
        broken = [shards[0][1:], *shards[1:]]
        with self.assertRaisesRegex(ValueError, f"dropped task.*{dropped.task_id}"):
            shards_mod.validate_shard_plan(tasks, broken)

    def test_validate_shard_plan_fails_if_a_scenario_is_duplicated(self):
        tasks = shards_mod.discover_tasks(ROOT)
        shards = shards_mod.plan_shards(tasks, 4)
        duplicated = shards[0][0]
        broken = [shards[0], [*shards[1], duplicated], *shards[2:]]
        with self.assertRaisesRegex(ValueError, f"duplicated task.*{duplicated.task_id}"):
            shards_mod.validate_shard_plan(tasks, broken)

    def test_unmeasured_new_scenario_is_scheduled_with_default_weight(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo = make_fake_repo(
                Path(scratch),
                scenarios=["brand-new-slice", "another-new-slice"],
                controls={"brand-new-slice": "new_ctrl"},
            )
            tasks = shards_mod.discover_tasks(repo)
            self.assertEqual(len(tasks), 3)
            self.assertTrue(all(t.estimated_seconds == shards_mod.DEFAULT_TASK_SECONDS for t in tasks))
            shards = shards_mod.plan_shards(tasks, 2)
            self.assertEqual({t.task_id for b in shards for t in b},
                             {"brand-new-slice", "brand-new-slice-negative", "another-new-slice"})


class LocalCheckpointTests(unittest.TestCase):
    def test_shortcuts_keeps_all_checkpoints_across_a_real_relaunch_boundary(self):
        verifier = shards_mod.load_local_verifier(ROOT)
        scenario = ROOT / "macos" / "verification" / "settings-shortcuts.json"
        names_by_phase = {
            "edit": ["shortcut-conflict"],
            "relaunch": ["shortcut-context-hints", "shortcut-defaults"],
        }
        control, expected = verifier.ACTION_CONTROLS[scenario.stem]
        with tempfile.TemporaryDirectory() as scratch:
            output = Path(scratch)
            for appearance in ("light", "dark"):
                for negative in (False, True):
                    with self.subTest(appearance=appearance, negative=negative):
                        folder = output / f"{appearance}-{int(negative)}"
                        folder.mkdir()

                        def app(argv, **_):
                            flags = dict(arg.split("=", 1) for arg in argv[1:] if "=" in arg)
                            phase = flags["--verify-phase"]
                            self.assertEqual(Path(flags["--verify-profile"]), folder / "profile")
                            phase_output = Path(flags["--verify-output"])
                            checkpoints = []
                            for name in names_by_phase[phase]:
                                png = f"{name}.png"
                                (phase_output / png).write_bytes(name.encode())
                                checkpoints.append({"name": name, "png": png})
                            failed = negative and phase == "edit"
                            (phase_output / "app-result.json").write_text(json.dumps({
                                "status": "failed" if failed else "passed",
                                "phase": phase, "pid": 101 if phase == "edit" else 102,
                                "source_sha": "candidate", "control": control if negative else "none",
                                "checkpoints": checkpoints, "assertion_failures": sorted(expected) if failed else [],
                            }), encoding="utf-8")
                            return subprocess.CompletedProcess(argv, int(failed))

                        with patch.object(verifier.subprocess, "run", side_effect=app):
                            result = verifier.run_edit_and_relaunch(
                                Path("test-app"), scenario, Path("test-fixture"), folder / "profile",
                                output, folder, appearance, negative, verifier.SHORTCUT_SETTINGS_PHASES,
                            )
                        self.assertEqual(result["status"], "failed" if negative else "passed", result.get("error"))
                        self.assertEqual(set(result["assertion_failures"]), expected if negative else set())
                        self.assertEqual([case["pid"] for case in result["processes"]], [101, 102])
                        self.assertEqual([point["name"] for point in result["checkpoints"]],
                                         ["shortcut-conflict", "shortcut-context-hints", "shortcut-defaults"])

    def test_video_settings_accepts_the_five_ordered_checkpoints_in_both_modes(self):
        verifier = shards_mod.load_local_verifier(ROOT)
        scenario = ROOT / "macos" / "verification" / "settings-video.json"
        names = [
            "settings-video-picture", "settings-video-screenshots",
            "player-rotated-frame", "player-fitted-frame", "settings-video-hdr",
        ]
        with tempfile.TemporaryDirectory() as scratch:
            output = Path(scratch)
            for appearance in ("light", "dark"):
                for negative in (False, True):
                    with self.subTest(appearance=appearance, negative=negative):
                        folder = output / f"{appearance}-{int(negative)}"
                        folder.mkdir()
                        status = "failed" if negative else "passed"
                        checkpoints = []
                        for name in names:
                            png = f"{name}.png"
                            (folder / png).write_bytes(name.encode())
                            checkpoints.append({"name": name, "png": png})
                        (folder / "app-result.json").write_text(json.dumps({
                            "status": status,
                            "checkpoints": checkpoints,
                            "assertion_failures": ["settings_video:rendered_rotation"] if negative else [],
                        }), encoding="utf-8")
                        with patch.object(verifier.subprocess, "run", return_value=subprocess.CompletedProcess([], int(negative))):
                            result = verifier.run_process(
                                Path("test-app"), scenario, Path("test-fixture"), folder / "profile",
                                output, folder, appearance, negative,
                            )

                        self.assertEqual(result["status"], status, result.get("error"))
                        self.assertEqual([point["name"] for point in result["checkpoints"]], names)
                        for point in result["checkpoints"]:
                            self.assertEqual(point["png_sha256"], verifier.digest(output / point["png"]))


class PlanCliTests(unittest.TestCase):
    def run_cli(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            capture_output=True, text=True,
        )

    def test_plan_cli_modes(self):
        with tempfile.TemporaryDirectory() as scratch:
            out_matrix = Path(scratch, "matrix.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "true",
                               "--ref-name", "mac-ci/pr-42", "--github-output", str(out_matrix))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_matrix.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "true")
            self.assertEqual(kv["mode"], "matrix")
            self.assertEqual(kv["shard_count"], "5")
            self.assertEqual(json.loads(kv["matrix"]), {
                "include": [{"shard": i, "total": 5} for i in range(1, 6)]
            })

            out_single = Path(scratch, "single.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "true",
                               "--ref-name", "mac-ci/verify/subtitle-lift/negative-abc123",
                               "--github-output", str(out_single))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_single.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "true")
            self.assertEqual(kv["mode"], "single")
            self.assertEqual(kv["shard_count"], "1")
            self.assertEqual(json.loads(kv["matrix"]), {"include": [{"shard": 1, "total": 1}]})

            out_skip = Path(scratch, "skip.out")
            res = self.run_cli("plan", "--shards", "5", "--run-smoke", "false",
                               "--ref-name", "main", "--github-output", str(out_skip))
            self.assertEqual(res.returncode, 0, res.stderr)
            kv = dict(line.split("=", 1) for line in out_skip.read_text().splitlines())
            self.assertEqual(kv["run_verify"], "false")
            self.assertEqual(kv["mode"], "skip")
            self.assertEqual(kv["shard_count"], "0")


class ExecutionAndAggregationTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory(prefix="okp-shard-test-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.repo = make_fake_repo(
            self.root / "repo",
            scenarios=["alpha", "beta", "feedback-dialog", "updates-status"],
            controls={"alpha": "ctrl_a", "beta": "ctrl_b", "updates-status": "bad_manifest_signature"},
        )
        self.build_dir = self.root / "build-artifact"
        self.zip_digest = make_fake_build_dir(self.build_dir, SHA)
        self.archive = self.build_dir / "ok-player-macos-arm64.zip"

    def run_all_shards(self, total=3, fail_tasks=()):
        verifier = make_fake_verifier(self.root / "fake-verify", fail_tasks=fail_tasks)
        shards_dir = self.root / "shards"
        codes = []
        for idx in range(1, total + 1):
            shard_out = shards_dir / f"macos-verify-shard-{idx}-{SHA}-1"
            code = shards_mod.main([
                "run-shard",
                "--root", str(self.repo),
                "--shard", str(idx),
                "--total", str(total),
                "--source-sha", SHA,
                "--zip", str(self.archive),
                "--output", str(shard_out),
                "--verifier", str(verifier),
            ])
            codes.append(code)
        return shards_dir, codes

    def test_sharded_run_and_aggregate_produces_complete_evidence_layout(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])

        merged = self.root / "merged"
        summary = self.root / "summary.md"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--summary", str(summary),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 0)

        # Build receipt files remain at artifact root.
        self.assertTrue((merged / "ok-player-macos-arm64.zip").is_file())
        self.assertIn(self.zip_digest, (merged / "SHA256SUMS.txt").read_text())
        self.assertTrue((merged / "snapshots" / "window-light.png").is_file())
        self.assertTrue((merged / "swift-test.log").is_file())

        # Every positive and negative task has result.json, screenshots, and per-scenario logs.
        expected_dirs = [
            "alpha", "alpha-negative", "beta", "beta-negative",
            "feedback-dialog", "updates-status", "updates-status-negative",
        ]
        self.assertEqual(sorted(p.name for p in (merged / "verify").iterdir()), expected_dirs)
        for name in expected_dirs:
            self.assertTrue((merged / "verify" / name / "result.json").is_file(), name)
            self.assertTrue((merged / "verify" / name / "verify.log").is_file(), name)
            self.assertTrue((merged / "verify" / name / "light" / "checkpoint.png").is_file(), name)
            self.assertTrue((merged / "verify" / name / "dark" / "app.log").is_file(), name)

        # Per-shard manifests and summary exist.
        self.assertEqual(
            sorted(p.name for p in (merged / "verify-shards").iterdir()),
            ["shard-1.json", "shard-2.json", "shard-3.json"],
        )
        self.assertTrue((merged / "verify-summary.txt").is_file())
        md = summary.read_text(encoding="utf-8")
        self.assertIn(self.zip_digest, md)
        self.assertIn("Verification shards", md)

    def test_aggregate_fails_when_a_scenario_output_is_dropped(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])
        # Drop one scenario from whichever shard ran it.
        dropped = False
        for shard_dir in shards_dir.iterdir():
            target = shard_dir / "verify" / "beta-negative"
            if target.is_dir():
                shutil.rmtree(target)
                dropped = True
        self.assertTrue(dropped)

        merged = self.root / "merged-dropped"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Missing verdict file verify/beta-negative/result.json",
                      (merged / "verify-summary.txt").read_text())

    def test_aggregate_fails_when_a_scenario_is_duplicated_across_shards(self):
        shards_dir, codes = self.run_all_shards(total=3)
        self.assertEqual(codes, [0, 0, 0])
        dirs = sorted(shards_dir.iterdir())
        source_dir = next((d / "verify" / "alpha") for d in dirs if (d / "verify" / "alpha").is_dir())
        other_shard = next(d for d in dirs if not (d / "verify" / "alpha").is_dir())
        shutil.copytree(source_dir, other_shard / "verify" / "alpha")

        merged = self.root / "merged-dup"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Duplicate scenario output 'alpha'", (merged / "verify-summary.txt").read_text())

    def test_aggregate_fails_if_a_shard_fails_or_is_missing(self):
        shards_dir, codes = self.run_all_shards(total=3, fail_tasks=("beta",))
        self.assertIn(1, codes)

        merged = self.root / "merged-fail"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "failure",
        ])
        self.assertEqual(code, 1)
        # Failing scenario evidence is still preserved for diagnosis.
        self.assertTrue((merged / "verify" / "beta" / "result.json").is_file())
        self.assertTrue((merged / "verify" / "beta" / "verify.log").is_file())

        # Remove shard 2 entirely to simulate a crashed runner.
        shutil.rmtree(shards_dir / f"macos-verify-shard-2-{SHA}-1")
        merged_missing = self.root / "merged-missing-shard"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged_missing),
            "--build-result", "success",
            "--verify-result", "success",
        ])
        self.assertEqual(code, 1)
        self.assertIn("Missing shard manifest(s): 2", (merged_missing / "verify-summary.txt").read_text())

    def test_single_mode_preserves_hosted_verify_layout_and_negative_exit(self):
        verifier = make_fake_verifier(self.root / "fake-verify-single")
        shards_dir = self.root / "single-shards"
        shard_out = shards_dir / f"macos-verify-shard-1-{SHA}-1"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--ref-name", "mac-ci/verify/alpha/negative-deadbeef",
            "--verifier", str(verifier),
        ])
        self.assertEqual(code, 1)

        merged = self.root / "merged-single"
        agg_code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "single",
            "--expected-shards", "1",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--shards-dir", str(shards_dir),
            "--output", str(merged),
            "--build-result", "success",
            "--verify-result", "failure",
        ])
        self.assertEqual(agg_code, 1)
        verdict = json.loads((merged / "verify" / "result.json").read_text())
        self.assertEqual(verdict["scenario"], "alpha")
        self.assertEqual(verdict["status"], "failed")
        self.assertTrue((merged / "ok-player-macos-arm64.zip").is_file())

    def test_single_mode_repeats_on_one_build_and_keeps_the_hosted_layout(self):
        task = shards_mod.parse_single_ref("mac-ci/verify/alpha/repeat-3/deadbeef")
        self.assertEqual((task.scenario, task.negative_control, task.repeats), ("alpha", False, 3))
        self.assertEqual(shards_mod.parse_single_ref("mac-ci/verify/alpha/negative-x").repeats, 1)
        for bad in ("repeat-0", "repeat-11", "repeat-x"):
            with self.assertRaises(ValueError):
                shards_mod.parse_single_ref(f"mac-ci/verify/alpha/{bad}/deadbeef")

        verifier = make_fake_verifier(self.root / "fake-verify-repeat")
        shard_out = self.root / "repeat-shards" / f"macos-verify-shard-1-{SHA}-1"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--ref-name", "mac-ci/verify/alpha/repeat-3/deadbeef",
            "--verifier", str(verifier),
        ])
        self.assertEqual(code, 0)
        self.assertTrue((shard_out / "verify" / "result.json").is_file())
        for repeat in (2, 3):
            self.assertTrue((shard_out / "verify" / "repeats" / str(repeat) / "result.json").is_file())
        manifest = json.loads((shard_out / "shard-meta" / "shard-1.json").read_text())
        results = manifest["tasks"][0]["repeat_results"]
        self.assertEqual([r["repeat"] for r in results], [1, 2, 3])
        self.assertTrue(all(r["actual_exit"] == 0 and r["verdict_status"] == "passed" for r in results))

    def test_aggregate_reports_build_failure_cleanly_when_verify_was_skipped(self):
        merged = self.root / "merged-build-fail"
        code = shards_mod.main([
            "aggregate",
            "--root", str(self.repo),
            "--mode", "matrix",
            "--expected-shards", "3",
            "--source-sha", SHA,
            "--build-dir", str(self.build_dir),
            "--output", str(merged),
            "--build-result", "failure",
            "--verify-result", "skipped",
        ])
        self.assertEqual(code, 1)
        summary = (merged / "verify-summary.txt").read_text()
        self.assertIn("Build job did not succeed (result=failure)", summary)
        self.assertNotIn("Missing shard manifest", summary)
        self.assertTrue((merged / "swift-test.log").is_file())

    def test_transient_harness_error_retries_once_but_assertion_failure_never_retries(self):
        state_file = self.root / "attempts.json"
        state_file.write_text("{}", encoding="utf-8")
        verifier = self.root / "flaky-verify"
        verifier.write_text(
            f"""#!/usr/bin/env python3
import argparse, json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("scenario")
parser.add_argument("--source-sha", required=True)
parser.add_argument("--zip", required=True)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--negative-control", action="store_true")
args = parser.parse_args()

state_path = Path({str(state_file)!r})
counts = json.loads(state_path.read_text(encoding="utf-8"))
task_id = f"{{args.scenario}}-negative" if args.negative_control else args.scenario
counts[task_id] = counts.get(task_id, 0) + 1
state_path.write_text(json.dumps(counts), encoding="utf-8")
args.output.mkdir(parents=True, exist_ok=True)

if task_id == "alpha" and counts[task_id] == 1:
    status, code = "error", 2
elif task_id == "beta":
    # Persistent assertion failure (exit 1) must NEVER be retried.
    status, code = "failed", 1
elif task_id == "feedback-dialog":
    # Persistent harness error (exit 2 twice) must fail the shard.
    status, code = "error", 2
elif args.negative_control and args.scenario != "updates-status":
    status, code = "failed", 1
else:
    status, code = "passed", 0

(args.output / "result.json").write_text(json.dumps({{
    "schema_version": 1, "scenario": args.scenario,
    "source_sha": args.source_sha, "status": status,
}}), encoding="utf-8")
print(f"{{status}}: attempt {{counts[task_id]}}")
raise SystemExit(code)
""",
            encoding="utf-8",
        )
        verifier.chmod(verifier.stat().st_mode | stat.S_IXUSR)

        shard_out = self.root / "retry-shard"
        code = shards_mod.main([
            "run-shard",
            "--root", str(self.repo),
            "--shard", "1",
            "--total", "1",
            "--source-sha", SHA,
            "--zip", str(self.archive),
            "--output", str(shard_out),
            "--verifier", str(verifier),
            "--error-retries", "1",
        ])
        self.assertEqual(code, 1)
        counts = json.loads(state_file.read_text(encoding="utf-8"))
        self.assertEqual(counts["alpha"], 2, "transient exit-2 harness error should retry once")
        self.assertEqual(counts["beta"], 1, "assertion failure (exit 1) must never be retried")
        self.assertEqual(counts["feedback-dialog"], 2, "persistent exit-2 should stop after 1 retry and fail")
        manifest = json.loads((shard_out / "shard-meta" / "shard-1.json").read_text(encoding="utf-8"))
        by_id = {entry["task_id"]: entry for entry in manifest["tasks"]}
        self.assertTrue(by_id["alpha"]["ok"])
        self.assertEqual(by_id["alpha"]["attempts"], 2)
        self.assertTrue((shard_out / "verify" / "alpha" / "verify-attempt-1.log").is_file())
        self.assertTrue((shard_out / "verify" / "alpha" / "result-attempt-1.json").is_file())
        self.assertFalse(by_id["beta"]["ok"])
        self.assertEqual(by_id["beta"]["attempts"], 1)
        self.assertFalse(by_id["feedback-dialog"]["ok"])
        self.assertEqual(by_id["feedback-dialog"]["attempts"], 2)


class WorkflowContractTests(unittest.TestCase):
    def test_workflow_builds_once_shards_verify_and_publishes_one_final_player_artifact(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        jobs = workflow["jobs"]
        self.assertEqual(set(jobs), {"build", "verify", "aggregate"})
        self.assertEqual(jobs["verify"]["needs"], "build")
        self.assertFalse(jobs["verify"]["strategy"]["fail-fast"])
        self.assertEqual(set(jobs["aggregate"]["needs"]), {"build", "verify"})

        uploaded = []
        for job_id, job in jobs.items():
            for step in job.get("steps", []):
                uses = step.get("uses", "")
                if uses.startswith("actions/upload-artifact@"):
                    uploaded.append((job_id, step["with"]["name"]))
        player_uploads = [entry for entry in uploaded if entry[1].startswith("macos-player-")]
        self.assertEqual(len(player_uploads), 1, uploaded)
        self.assertEqual(player_uploads[0][0], "aggregate")
        self.assertEqual(player_uploads[0][1], "macos-player-${{ env.SOURCE_SHA }}-${{ github.run_id }}")


if __name__ == "__main__":
    unittest.main()
