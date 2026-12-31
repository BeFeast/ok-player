#!/usr/bin/env python3
"""The Forgejo-to-GitHub macOS bridge reports green only for a passed, verified build."""
import hashlib
import http.client
import calendar
import http.server
import importlib.util
import io
import json
import os
from pathlib import Path
import plistlib
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock
import urllib.error
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "mac-ci-bridge.py"
spec = importlib.util.spec_from_file_location("mac_ci_bridge", SCRIPT)
bridge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bridge)

SHA = "a" * 40
REF = "mac-ci/pr-7"


def artifact_zip(archive=b"app bytes", listed=None, name="ok-player-macos-arm64.zip"):
    """The GitHub artifact as the workflow uploads it."""
    digest = listed or hashlib.sha256(archive).hexdigest()
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as bundle:
        bundle.writestr(name, archive)
        bundle.writestr("SHA256SUMS.txt", f"{digest}  {name}\n")
        bundle.writestr("signing.txt", "mode=ad-hoc\n")
        bundle.writestr("snapshots/window-light.png", b"png")
    return buffer.getvalue()


class FakeGitHub:
    """A run that appears after the push and moves through the given states."""

    def __init__(self, states, artifact=None, start_after=1, existing=()):
        self.states = list(states)
        self.artifact = artifact
        self.start_after = start_after
        self.existing = [self._run(run_id, "completed", "success") for run_id in existing]
        self.polls = 0
        self.cancelled = []
        self.reruns = []

    @staticmethod
    def _run(run_id, status, conclusion=None):
        return {"id": run_id, "status": status, "conclusion": conclusion,
                "html_url": f"https://github.example/runs/{run_id}"}

    def _current(self):
        status, conclusion = self.states[min(self.polls, len(self.states) - 1)]
        return {**self._run(100, status, conclusion), "run_attempt": 1 + len(self.reruns)}

    def runs(self, ref, sha):
        self.start_after -= 1
        return self.existing + ([self._current()] if self.start_after < 0 else [])

    def run(self, run_id):
        self.polls += 1
        return self._current()

    def cancel(self, run_id):
        self.cancelled.append(run_id)

    def rerun_failed(self, run_id):
        self.reruns.append(run_id)

    def artifacts(self, run_id):
        if self.artifact is None:
            return []
        return [{"name": f"macos-player-{SHA}-1", "archive_download_url": "zip", "expired": False}]

    def download(self, url):
        return self.artifact

    def jobs(self, run_id):
        return [{"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)", "conclusion": "failure",
                 "steps": [{"name": "Build app", "conclusion": "failure"}]}]

    def annotations(self, job_id):
        return []

    def job_log(self, job_id):
        return "error: cannot find 'PaletteRole' in scope\n"


class FakeRemote:
    def __init__(self, existing_sha=None):
        self.refs = {REF: existing_sha} if existing_sha else {}
        self.events = []

    def sha_of(self, ref):
        return self.refs.get(ref)

    def push(self, sha, ref):
        self.events.append(("push", sha, ref))
        self.refs[ref] = sha

    def delete(self, ref):
        self.events.append(("delete", ref))
        self.refs.pop(ref, None)

    def delete_if_at(self, ref, sha):
        if self.refs.get(ref) == sha:
            self.delete(ref)
            return True
        return False


class Clock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


def run_bridge(github, remote=None, timeout=3600, download_dir=None, ref=REF, **kwargs):
    clock, lines = Clock(), []
    remote = remote or FakeRemote()
    subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                            poll_seconds=30, start_timeout=300)
    passed, report = subject.run(SHA, ref, timeout, download_dir, **kwargs)
    return passed, report, lines, remote


IN_PROGRESS = [("queued", None), ("in_progress", None)]


class BridgeOutcomeTests(unittest.TestCase):
    def test_passed_run_with_a_verified_archive_is_green_and_cleans_up(self):
        github = FakeGitHub(IN_PROGRESS + [("completed", "success")], artifact_zip())
        with tempfile.TemporaryDirectory() as scratch:
            passed, report, _, remote = run_bridge(github, download_dir=scratch)
            self.assertTrue(Path(scratch, "ok-player-macos-arm64.zip").exists())
            self.assertTrue(Path(scratch, "snapshots", "window-light.png").exists())
        self.assertTrue(passed, report)
        digest = hashlib.sha256(b"app bytes").hexdigest()
        self.assertIn(f"ok-player-macos-arm64.zip SHA-256: `{digest}`", report)
        self.assertIn("GitHub run: https://github.example/runs/100", report)
        self.assertIn("signing.txt: mode=ad-hoc", report)
        self.assertEqual(remote.events, [("push", SHA, REF), ("delete", REF)])

    def test_failed_run_is_red_even_with_an_archive_and_prints_the_failing_log(self):
        github = FakeGitHub(IN_PROGRESS + [("completed", "failure")], artifact_zip())
        passed, report, lines, remote = run_bridge(github)
        self.assertFalse(passed)
        self.assertIn("Conclusion: failure", report)
        self.assertIn("  error: cannot find 'PaletteRole' in scope", lines)
        self.assertNotIn(REF, remote.refs)

    def test_cancelled_run_is_red(self):
        passed, report, _, _ = run_bridge(FakeGitHub([("completed", "cancelled")], artifact_zip()))
        self.assertFalse(passed)
        self.assertIn("Conclusion: cancelled", report)

    def test_passed_run_whose_archive_does_not_match_its_checksum_is_red(self):
        github = FakeGitHub([("completed", "success")], artifact_zip(listed="0" * 64))
        passed, report, _, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertTrue(any("does not match" in line for line in report), report)

    def test_passed_run_without_an_artifact_is_red(self):
        passed, report, _, _ = run_bridge(FakeGitHub([("completed", "success")], artifact=None))
        self.assertFalse(passed)
        self.assertIn("The run published no macOS artifact.", report)

    def test_run_that_outlasts_the_deadline_is_red_and_cancelled(self):
        github = FakeGitHub([("in_progress", None)], artifact_zip())
        passed, report, _, remote = run_bridge(github, timeout=600)
        self.assertFalse(passed)
        self.assertIn("Conclusion: timed out (bridge deadline)", report)
        self.assertEqual(github.cancelled, [100])
        self.assertNotIn(REF, remote.refs)

    def test_run_that_never_starts_is_red(self):
        github = FakeGitHub([("completed", "success")], artifact_zip(), start_after=10_000)
        passed, report, _, remote = run_bridge(github)
        self.assertFalse(passed)
        self.assertTrue(any("no .github/workflows/macos-player-preview.yml run started" in line
                            for line in report), report)
        self.assertNotIn(REF, remote.refs)

    def test_an_earlier_green_run_of_the_same_commit_is_not_taken_for_this_one(self):
        # The new run shows up only on the third poll, so the first polls see nothing
        # but the earlier green run 99 and must keep waiting.
        github = FakeGitHub([("completed", "failure")], artifact_zip(), existing=[99], start_after=3)
        passed, report, _, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertIn("GitHub run: https://github.example/runs/100", report)
        self.assertNotIn("GitHub run: https://github.example/runs/99", report)

    def test_branch_already_at_the_commit_is_recreated_so_the_push_starts_a_run(self):
        remote = FakeRemote(existing_sha=SHA)
        run_bridge(FakeGitHub([("completed", "success")], artifact_zip()), remote=remote)
        self.assertEqual(remote.events[:2], [("delete", REF), ("push", SHA, REF)])

    def test_a_run_started_but_not_yet_seen_is_cancelled_when_the_bridge_is_stopped(self):
        github, remote = FakeGitHub([("queued", None)], start_after=2), FakeRemote()

        def stopped(_seconds):
            raise SystemExit(143)

        subject = bridge.Bridge(github, remote, out=lambda line: None, sleep=stopped, clock=Clock())
        with self.assertRaises(SystemExit):
            subject.run(SHA, REF, 3600)
        self.assertEqual(github.cancelled, [100])
        self.assertIsNone(remote.sha_of(REF))

    def test_branch_moved_by_a_newer_push_is_left_alone(self):
        remote = FakeRemote()

        class Superseded(FakeGitHub):
            def run(self, run_id):
                remote.refs[REF] = "b" * 40
                return super().run(run_id)

        run_bridge(Superseded([("in_progress", None), ("completed", "cancelled")]), remote=remote)
        self.assertEqual(remote.refs[REF], "b" * 40)

    class ManyArtifacts(FakeGitHub):
        """What a sharded run publishes. The build is there before the last attempt starts."""

        def __init__(self, conclusion="success", without=()):
            super().__init__([("completed", conclusion)], artifact_zip())
            self.without, self.downloaded = without, []

        def _current(self):
            return {**super()._current(), "run_started_at": "2026-12-24T08:00:00Z"}

        def artifacts(self, run_id):
            return [{"name": f"{name}-{SHA}-1", "archive_download_url": url, "expired": url in self.without,
                     "created_at": f"2026-12-24T{hour}:00:00Z"}
                    for name, url, hour in (("macos-player", "evidence", "09"),
                                            ("macos-build", "build", "07"),
                                            ("macos-build", "failed-build", "06"),
                                            ("macos-unit-tests-2-failed-a1", "red-units", "08"),
                                            ("macos-unit-tests-2-passed-a2", "units", "08"),
                                            ("macos-verify-shard-1", "shard", "08"))]

        def download(self, url):
            self.downloaded.append(url)
            return super().download(url)

    def collected(self, *args, ref=REF, **options):
        github = self.ManyArtifacts(*args, **options)
        with tempfile.TemporaryDirectory() as scratch:
            passed, report, _, _ = run_bridge(github, download_dir=scratch, ref=ref)
            self.assertTrue(Path(scratch, "ok-player-macos-arm64.zip").exists(), report)
        return passed, github.downloaded

    def test_a_run_that_passed_costs_only_its_newest_build_and_the_logs_of_the_unit_tests(self):
        self.assertEqual(self.collected(), (True, ["build", "units"]))

    def test_a_single_scenario_that_passed_brings_its_verdict(self):
        ref = f"mac-ci/verify/welcome-return/{'0' * 32}-from-{'c' * 40}"
        self.assertEqual(self.collected(ref=ref), (True, ["evidence"]))

    def test_a_run_that_failed_brings_the_whole_evidence(self):
        self.assertEqual(self.collected("failure"), (False, ["evidence"]))

    def test_a_run_that_passed_without_a_build_artifact_brings_the_evidence(self):
        self.assertEqual(self.collected(without=("build", "failed-build")), (True, ["evidence"]))

    def test_a_damaged_build_is_not_green_because_the_evidence_is_there(self):
        class Damaged(self.ManyArtifacts):
            def download(self, url):
                super().download(url)
                return artifact_zip(listed="0" * 64) if url == "build" else self.artifact

        github = Damaged()
        self.assertFalse(run_bridge(github)[0])
        self.assertEqual(github.downloaded, ["build", "units"])

    def test_failed_verify_shard_makes_multi_job_run_red_and_prints_shard_log(self):
        class ShardedFailureGitHub(FakeGitHub):
            def jobs(self, run_id):
                return [
                    {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)", "conclusion": "success",
                     "steps": [{"name": "Build app", "conclusion": "success"}]},
                    {"id": 2, "name": "Verify relocated ZIP at 2× (shard 2/5)", "conclusion": "failure",
                     "steps": [{"name": "Run assigned 2× verification shard", "conclusion": "failure"}]},
                    {"id": 3, "name": "Aggregate macOS build and verification", "conclusion": "failure",
                     "steps": [{"name": "Merge evidence and verify shard completeness", "conclusion": "failure"}]},
                ]

            def job_log(self, job_id):
                if job_id == 2:
                    return "::error::Scenario osc-status returned 1, expected 0\n"
                return "::error::Task osc-status (shard 2) exited 1, expected 0\n"

        github = ShardedFailureGitHub([("completed", "failure")], artifact_zip())
        passed, report, lines, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertIn("Conclusion: failure", report)
        self.assertIn("  ::error::Scenario osc-status returned 1, expected 0", lines)
        self.assertIn("  ::error::Task osc-status (shard 2) exited 1, expected 0", lines)


# Job lists and check-run annotations recorded from real GitHub runs of the macOS
# workflow; mac-ci-bridge-runs.json says per case which run it comes from.
RECORDED = json.loads((Path(__file__).with_name("mac-ci-bridge-runs.json")).read_text(encoding="utf-8"))


class RecordedGitHub(FakeGitHub):
    """A run that ends as a recorded GitHub run did, with that run's jobs."""

    def __init__(self, case, artifact=None):
        recorded = RECORDED[case]
        state = (recorded["run"]["status"], recorded["run"]["conclusion"])
        super().__init__([state], artifact)
        self.recorded = recorded
        self.annotation_reads = []

    def jobs(self, run_id):
        return self.recorded["jobs"]

    def annotations(self, job_id):
        self.annotation_reads.append(job_id)
        if str(job_id) not in self.recorded["annotations"]:
            raise bridge.BridgeError("GitHub GET check-runs annotations answered 403")
        return self.recorded["annotations"][str(job_id)]

    def job_log(self, job_id):
        return f"log of job {job_id}\n"


def diagnose_recorded(case, deadline=False):
    recorded = RECORDED[case]
    annotations = {int(job_id): notes for job_id, notes in recorded["annotations"].items()}
    return bridge.diagnose(recorded["jobs"], annotations, SHA, deadline=deadline)


class DiagnosisTests(unittest.TestCase):
    """#1226: say why a run failed before looking for its ZIP."""

    def assert_retry_hint(self, diagnosis):
        self.assertIn(f"The check stays failed until {SHA[:12]} completes the build and every "
                      "verification shard in one run; rerun the macOS PR check for this commit.",
                      diagnosis.lines)

    def test_zero_step_cancellation_with_the_capacity_annotation_is_a_runner_allocation_failure(self):
        diagnosis = diagnose_recorded("allocation_with_capacity_annotation")
        self.assertEqual(diagnosis.kind, "runner_allocation")
        self.assertIn("Cause: hosted runner allocation failure: 'Build Apple Silicon app (GitHub-hosted)' "
                      "never got a macos-26 runner (GitHub: the job was not acquired by a hosted runner). "
                      "It ran no step and built nothing.", diagnosis.lines)
        self.assertIn("GitHub noted a macOS arm64 capacity constraint.", diagnosis.lines)
        self.assertFalse(any("build or test failure" in line for line in diagnosis.lines), diagnosis.lines)
        self.assert_retry_hint(diagnosis)

    def test_zero_step_cancellation_without_an_annotation_is_still_a_runner_allocation_failure(self):
        diagnosis = diagnose_recorded("allocation_without_annotation")
        self.assertEqual(diagnosis.kind, "runner_allocation")
        self.assertIn("Cause: hosted runner allocation failure: 'Verify relocated ZIP at 2× (shard 3/3)' "
                      "never got a macos-26 runner (no runner was assigned and no step ran). "
                      "It ran no step and built nothing.", diagnosis.lines)
        self.assertNotIn("GitHub noted a macOS arm64 capacity constraint.", diagnosis.lines)
        self.assert_retry_hint(diagnosis)

    def test_zero_step_job_cancelled_by_a_person_is_not_an_allocation_failure(self):
        recorded = RECORDED["allocation_without_annotation"]
        job = next(job for job in recorded["jobs"] if job["runner_id"] == 0)
        notes = {job["id"]: [{"message": "The run was canceled by @someone.", "annotation_level": "failure"}]}
        diagnosis = bridge.diagnose(recorded["jobs"], notes, SHA)
        self.assertNotEqual(diagnosis.kind, "runner_allocation")

    def test_build_failure_is_an_application_failure(self):
        diagnosis = diagnose_recorded("build_failure")
        self.assertEqual(diagnosis.kind, "application")
        self.assertIn("Cause: build or test failure in 'Build Apple Silicon app (GitHub-hosted)': "
                      "'Build app' failure.", diagnosis.lines)
        self.assertFalse(any("allocation" in line for line in diagnosis.lines), diagnosis.lines)
        self.assertEqual(diagnosis.quiet_jobs, set())

    def test_shard_cancelled_while_its_tests_ran_is_a_verification_failure_not_allocation(self):
        diagnosis = diagnose_recorded("verification_failure_after_steps_ran")
        self.assertEqual(diagnosis.kind, "application")
        self.assertIn("Cause: build or test failure in 'Verify relocated ZIP at 2× (shard 2/3)': "
                      "'Run assigned 2× verification shard' cancelled.", diagnosis.lines)
        self.assertFalse(any("allocation" in line for line in diagnosis.lines), diagnosis.lines)

    def test_failed_upload_after_the_build_ran_is_an_artifact_upload_failure(self):
        diagnosis = diagnose_recorded("artifact_upload_failure_after_build_ran")
        self.assertEqual(diagnosis.kind, "artifact_upload")
        self.assertIn("Cause: artifact upload failed after 'Build Apple Silicon app (GitHub-hosted)' ran: "
                      "'Upload build receipt for verification shards'.", diagnosis.lines)
        self.assertFalse(any("build or test failure" in line or "allocation" in line
                             for line in diagnosis.lines), diagnosis.lines)

    def test_bridge_deadline_is_its_own_cause(self):
        diagnosis = diagnose_recorded("bridge_deadline_while_queued", deadline=True)
        self.assertEqual(diagnosis.kind, "bridge_deadline")
        self.assertTrue(diagnosis.lines[0].startswith("Cause: bridge deadline (#1154)"), diagnosis.lines)
        self.assertIn("Still waiting for a hosted runner at the deadline: "
                      "'Build Apple Silicon app (GitHub-hosted)'", diagnosis.lines)
        self.assertFalse(any("allocation failure" in line for line in diagnosis.lines), diagnosis.lines)


class RecordedBridgeTests(unittest.TestCase):
    """The bridge's summary, log and exit for the recorded runs."""

    def test_allocation_failure_is_reported_before_the_missing_zip_and_stays_red(self):
        github = RecordedGitHub("allocation_with_capacity_annotation", artifact=None)
        passed, report, lines, remote = run_bridge(github, timeout=90 * 60)
        self.assertFalse(passed)
        cause = next(i for i, line in enumerate(report) if line.startswith("Cause: hosted runner allocation"))
        missing = report.index("The run published no macOS artifact: a job never got a runner.")
        self.assertLess(report.index("Conclusion: failure"), cause)
        self.assertLess(cause, missing)
        self.assertIn("::error::" + report[cause], lines)
        # The aggregate job only failed because the build never ran: its log is noise.
        self.assertNotIn("Last 1 log lines of 'Aggregate macOS build and verification':", lines)
        # GitHub never found a runner, not even for the reruns.
        self.assertEqual(github.reruns, [100] * bridge.MAX_ALLOCATION_RERUNS)
        self.assertEqual(github.annotation_reads, [151975818810] * (1 + bridge.MAX_ALLOCATION_RERUNS))
        self.assertNotIn(REF, remote.refs)

    def test_allocation_failure_without_readable_annotations_is_reported_and_red(self):
        github = RecordedGitHub("allocation_without_annotation", artifact_zip())
        passed, report, lines, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertTrue(any(line.startswith("Cause: hosted runner allocation failure: "
                                            "'Verify relocated ZIP at 2× (shard 3/3)'") for line in report), report)
        self.assertTrue(any(line.startswith("warning: could not read the annotations") for line in lines), lines)

    def test_build_failure_prints_the_failing_logs(self):
        github = RecordedGitHub("build_failure", artifact=None)
        passed, report, lines, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertIn("Cause: build or test failure in 'Build Apple Silicon app (GitHub-hosted)': "
                      "'Build app' failure.", report)
        self.assertIn("Last 1 log lines of 'Build Apple Silicon app (GitHub-hosted)':", lines)
        self.assertIn("Last 1 log lines of 'Aggregate macOS build and verification':", lines)
        self.assertIn("The run published no macOS artifact.", report)

    def test_upload_failure_is_reported(self):
        github = RecordedGitHub("artifact_upload_failure_after_build_ran", artifact=None)
        passed, report, _, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertIn("The build ran; its artifact did not reach GitHub, so later jobs had nothing to verify.",
                      report)

    def test_bridge_deadline_reads_the_jobs_cancels_and_stays_red(self):
        github = RecordedGitHub("bridge_deadline_while_queued", artifact=None)
        passed, report, _, remote = run_bridge(github, timeout=600)
        self.assertFalse(passed)
        self.assertIn("Conclusion: timed out (bridge deadline)", report)
        self.assertTrue(any(line.startswith("Cause: bridge deadline (#1154)") for line in report), report)
        self.assertEqual(github.cancelled, [100])
        self.assertNotIn(REF, remote.refs)

    def test_forgejo_status_names_the_cause(self):
        class Statuses:
            def __init__(self):
                self.posted = []

            def status(self, sha, state, description, target_url=None):
                self.posted.append((state, description))

        statuses, clock = Statuses(), Clock()
        subject = bridge.Bridge(RecordedGitHub("allocation_with_capacity_annotation"), FakeRemote(),
                                out=lambda line: None, sleep=clock.sleep, clock=clock, forgejo=statuses)
        passed, _ = subject.run(SHA, REF, 3600)
        self.assertFalse(passed)
        self.assertEqual(statuses.posted[-1], ("failure", "macOS build failure: hosted runner not allocated"))


def settled_jobs(aggregate="success", build="success", helper="queued", attempt=1, runner=0):
    """The jobs of a run whose aggregate job is done, with a helper in the given state."""
    done = helper not in ("queued", "in_progress")
    return [
        {"id": 1, "name": bridge.BUILD_JOB, "status": "completed", "conclusion": build, "runner_id": 1,
         "run_attempt": attempt, "steps": [{"name": "Verify a part (1)", "conclusion": build}]},
        {"id": 3, "name": f"{bridge.HELPER_JOB} (1)", "status": "completed" if done else helper,
         "conclusion": helper if done else None, "runner_id": runner, "run_attempt": attempt,
         "steps": [{"name": "Verify a part (1)", "conclusion": helper}] if runner else []},
        {"id": 4, "name": bridge.AGGREGATE_JOB, "status": "completed", "conclusion": aggregate, "runner_id": 4,
         "run_attempt": attempt, "steps": [{"name": "Merge evidence and verify shard completeness",
                                           "conclusion": aggregate}]},
    ]


class SettledGitHub(FakeGitHub):
    """A run whose aggregate job is done; GitHub ends it only when it is cancelled."""

    def __init__(self, jobs, status="in_progress", conclusion=None):
        super().__init__([(status, conclusion)], artifact_zip())
        self.listed = jobs

    def cancel(self, run_id):
        super().cancel(run_id)
        self.states = [("completed", "cancelled")]

    def jobs(self, run_id):
        return self.listed

    def job_log(self, job_id):
        return f"log of job {job_id}\n"


class ArtifactListTests(unittest.TestCase):
    def test_the_list_goes_beyond_the_first_page(self):
        # Every part leaves a claim and a result, and each attempt adds its own.
        class Paged(bridge.GitHub):
            def _json(self, method, path, body=None):
                page, = (int(number) for number in re.findall(r"&page=(\d+)", path))
                names = [{"name": f"macos-claim-{number}"} for number in range(130)]
                return {"artifacts": names[(page - 1) * 100:page * 100]}

        self.assertEqual(len(Paged("o/r", "t").artifacts(7)), 130)


class SpareHelperTests(unittest.TestCase):
    """The aggregate job is the verdict: a helper that got no Mac neither delays nor fails it."""

    def timed(self, github):
        clock, lines = Clock(), []
        subject = bridge.Bridge(github, FakeRemote(), out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 135 * 60, max_timeout_seconds=140 * 60)
        return passed, report, lines, clock.now

    def test_a_queued_helper_does_not_hold_a_passed_run_back(self):
        github = SettledGitHub(settled_jobs())
        passed, report, _, seconds = self.timed(github)
        self.assertTrue(passed, report)
        self.assertLess(seconds, 60)
        self.assertEqual((github.cancelled, github.reruns), ([100], []))
        self.assertFalse(any(line.startswith("Cause:") for line in report), report)

    def test_a_helper_that_never_got_a_mac_does_not_fail_a_passed_run(self):
        for conclusion in ("cancelled", "failure"):
            github = SettledGitHub(settled_jobs(helper="cancelled"), "completed", conclusion)
            passed, report, _, _ = self.timed(github)
            self.assertTrue(passed, report)
            self.assertEqual((github.cancelled, github.reruns), ([], []))

    def test_a_helper_that_is_just_ending_may_end(self):
        github = SettledGitHub(settled_jobs(helper="in_progress", runner=3))
        github.states = [("in_progress", None), ("in_progress", None), ("completed", "success")]
        passed, report, _, _ = self.timed(github)
        self.assertTrue(passed, report)
        self.assertEqual(github.cancelled, [])

    def test_a_failed_scenario_is_red_at_once_and_not_run_again_for_want_of_a_mac(self):
        for helper, status, conclusion in (("queued", "in_progress", None), ("cancelled", "completed", "failure")):
            with self.subTest(helper=helper):
                github = SettledGitHub(settled_jobs("failure", helper=helper), status, conclusion)
                passed, report, lines, seconds = self.timed(github)
                self.assertFalse(passed)
                self.assertLess(seconds, 120)
                self.assertEqual(github.reruns, [])
                self.assertFalse(any("allocation" in line for line in report), report)
                self.assertIn("  log of job 4", lines)

    def test_the_verdict_is_the_job_list_that_ended_the_wait(self):
        class ReadOnce(SettledGitHub):
            reads = 0

            def jobs(self, run_id):
                self.reads += 1
                if self.reads > 1:
                    raise bridge.BridgeError("GitHub GET jobs answered 403")
                return super().jobs(run_id)

        passed, report, _, _ = self.timed(ReadOnce(settled_jobs()))
        self.assertTrue(passed, report)

    def refusing(self, method, times):
        """A run whose helper got no Mac, while GitHub refuses the first reads of `method`."""
        github = SettledGitHub(settled_jobs(helper="cancelled"), "completed", "failure")
        if method == "run":
            github.states = [("queued", None), ("completed", "failure")]
        answer, left = getattr(github, method), [times]

        def read(run_id):
            if left[0]:
                left[0] -= 1
                raise bridge.BridgeError(f"GitHub GET {method} answered 403")
            return answer(run_id)
        setattr(github, method, read)
        return github

    def test_an_unreadable_answer_is_asked_for_again_and_never_taken_for_an_empty_one(self):
        for method in ("jobs", "run"):
            with self.subTest(method=method):
                passed, report, _, _ = self.timed(self.refusing(method, 5))
                self.assertTrue(passed, report)
                github = self.refusing(method, 10_000)
                if method == "run":
                    github.listed = github.listed[:1]  # no verdict of the aggregate yet
                passed, report, _, seconds = self.timed(github)
                self.assertFalse(passed)
                self.assertLess(seconds, 8 * 60)
                self.assertTrue(any(line.startswith("Bridge error: GitHub GET") for line in report), report)

    def test_a_helper_that_ran_no_step_is_no_cause_whoever_cancelled_it(self):
        jobs = settled_jobs("failure", build="failure", helper="cancelled")
        jobs[0]["steps"] = [{"name": "Upload of the evidence failed", "conclusion": "failure"}]
        notes = {3: [{"message": "The run was canceled by @someone.", "annotation_level": "failure"}]}
        diagnosis = bridge.diagnose(jobs, notes, SHA)
        self.assertEqual(diagnosis.kind, "artifact_upload", diagnosis.lines)
        self.assertFalse(any(bridge.HELPER_JOB in line for line in diagnosis.lines))

    def test_helpers_that_still_ask_for_a_mac_do_not_hold_back_the_result(self):
        # Some were refused, one is asking, and the rest of the list has not had its turn.
        jobs = settled_jobs("success", helper="cancelled")
        for number, status in enumerate(("queued", "queued", "waiting", "pending"), start=2):
            jobs.append({"id": 10 + number, "name": f"{bridge.HELPER_JOB} ({number})", "status": status,
                         "conclusion": None, "runner_id": 0, "run_attempt": 1, "steps": []})
        github = SettledGitHub(jobs)
        passed, report, _, seconds = self.timed(github)
        self.assertTrue(passed, report)
        self.assertLessEqual(seconds, 60)
        self.assertEqual(github.cancelled, [100], "nobody asks for a Mac any more")

    def test_a_red_build_job_is_never_green_whatever_the_aggregate_says(self):
        github = SettledGitHub(settled_jobs("success", build="failure"), "completed", "failure")
        self.assertFalse(self.timed(github)[0])

    def test_the_verdict_of_an_earlier_attempt_does_not_count(self):
        jobs = settled_jobs("success", attempt=1)
        self.assertTrue(bridge.verified({"run_attempt": 1}, jobs))
        self.assertFalse(bridge.verified({"run_attempt": 2}, jobs))

    def test_a_queued_run_costs_none_of_the_time_to_run(self):
        build = {"id": 1, "name": bridge.BUILD_JOB, "status": "queued", "conclusion": None}
        helper = {"id": 2, "name": f"{bridge.HELPER_JOB} (1)", "status": "queued", "conclusion": None}
        self.assertFalse(bridge.has_active_job({"status": "in_progress"}, [build, helper]))
        self.assertTrue(bridge.has_active_job({"status": "in_progress"}, [build, dict(helper, status="in_progress")]))
        # The job that waits for the build's Mac is no work: the time in the queue is not counted.
        gate = {"id": 3, "name": bridge.GATE_JOB, "status": "in_progress", "conclusion": None}
        self.assertFalse(bridge.has_active_job({"status": "in_progress"}, [build, gate]))
        self.assertTrue(bridge.spare_helper(dict(gate, status="completed", conclusion="failure",
                                                 steps=[{"name": bridge.GATE_JOB, "conclusion": "failure"}])))

    def test_a_refused_build_is_still_run_again_whatever_became_of_the_helpers(self):
        recorded = RECORDED["allocation_with_capacity_annotation"]
        annotations = {int(job_id): notes for job_id, notes in recorded["annotations"].items()}

        def kind(conclusion, *steps):
            helper = {"id": 9, "name": f"{bridge.HELPER_JOB} (1)", "status": "completed", "conclusion": conclusion,
                      "runner_id": 5, "steps": [{"name": name, "conclusion": result} for name, result in steps]}
            return bridge.diagnose([*recorded["jobs"], helper], annotations, SHA).kind

        for name in bridge.WAIT_STEPS:
            self.assertEqual(kind("failure", ("Rust core tests", "success"), (name, "failure")), "runner_allocation")
        # The bridge cancels the run once the aggregate has failed, in the middle of a test.
        self.assertEqual(kind("cancelled", ("Rust session tests", "cancelled")), "runner_allocation")
        # What a helper found is still a cause.
        self.assertEqual(kind("failure", ("A Rust unit test failed", "failure")), "application")
        self.assertEqual(kind("failure", (bridge.WAIT_STEPS[1], "failure"), ("Verify a part (1)", "failure")),
                         "application")


class AllocationRerunTests(unittest.TestCase):
    """A run that failed only for want of a runner has its failed jobs run again."""

    class Recovering(RecordedGitHub):
        """The recorded failure first, then a green attempt once the failed jobs run again."""

        def __init__(self, case="allocation_without_annotation", starts=True, refuses=False):
            super().__init__(case, artifact_zip())
            self.starts, self.refuses = starts, refuses

        def _current(self):
            if not (self.reruns and self.starts):
                return {**super()._current(), "run_attempt": 1}
            return {**self._run(100, "completed", "success"), "run_attempt": 2}

        def rerun_failed(self, run_id):
            super().rerun_failed(run_id)
            if self.refuses:
                raise bridge.BridgeError("GitHub POST rerun-failed-jobs answered 403")

    def test_failed_jobs_run_again_and_the_same_run_turns_green(self):
        github = self.Recovering()
        passed, report, _, remote = run_bridge(github)
        self.assertTrue(passed, report)
        self.assertEqual(github.reruns, [100])
        self.assertEqual([event[0] for event in remote.events], ["push", "delete"])
        self.assertIn("Conclusion: success", report)
        self.assertFalse(any(line.startswith("Cause:") for line in report), report)

    def test_a_build_refused_for_an_hour_is_still_asked_for_until_the_time_runs_out(self):
        # GitHub run 51306459405 was refused three times in 50 minutes, and the bridge gave
        # up with 90 of its 140 minutes left.
        clock = Clock()

        class RefusedEveryQuarter(self.Recovering):
            def __init__(self, refusals):
                super().__init__("allocation_with_capacity_annotation")
                self.refusals, self.asked = refusals, [0.0]

            def _current(self):
                attempt = len(self.asked)
                if clock.now < self.asked[-1] + 15 * 60:
                    return {**self._run(100, "queued"), "run_attempt": attempt}
                outcome = "failure" if attempt <= self.refusals else "success"
                return {**self._run(100, "completed", outcome), "run_attempt": attempt}

            def jobs(self, run_id):
                going = self._current()["status"] != "completed"
                return [] if going else super().jobs(run_id)

            def rerun_failed(self, run_id):
                super().rerun_failed(run_id)
                self.asked.append(clock.now)

        for refusals in (4, 99):
            with self.subTest(refusals=refusals):
                clock.now = 0.0
                github = RefusedEveryQuarter(refusals)
                subject = bridge.Bridge(github, FakeRemote(), out=lambda line: None, sleep=clock.sleep,
                                        clock=clock, poll_seconds=30, start_timeout=300)
                passed, report = subject.run(SHA, REF, 90 * 60, max_timeout_seconds=140 * 60)
                self.assertEqual(passed, refusals == 4, report)
                self.assertGreaterEqual(len(github.reruns), 4)
                # The last request still left the time a build and its shards need.
                self.assertLessEqual(github.asked[-1], (140 - bridge.BUILD_RERUN_MINUTES) * 60)

    def test_a_rerun_that_github_took_despite_an_error_is_followed(self):
        github = self.Recovering(refuses=True)
        passed, report, _, _ = run_bridge(github)
        self.assertTrue(passed, report)
        self.assertEqual(github.reruns, [100])

    def test_a_rerun_that_never_starts_leaves_the_check_red_with_its_cause(self):
        github = self.Recovering(starts=False)
        passed, report, _, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertEqual(github.reruns, [100])
        self.assertEqual(github.cancelled, [100], "an attempt that starts unseen must not keep a Mac busy")
        self.assertTrue(any(line.startswith("Cause: hosted runner allocation failure") for line in report), report)

    def test_rerun_requires_a_readable_last_attempt_before_cancelling(self):
        for readable in [(), (0,), (2,), (4, 5)]:
            with self.subTest(readable=readable):
                clock = Clock()
                github = self.Recovering(starts=False)
                outage = bridge.BridgeError("network unavailable", transient=True)
                replies = [github._current() if i in readable else outage for i in range(6)]
                subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None,
                                        sleep=clock.sleep, clock=clock)
                with mock.patch.object(github, "run", side_effect=replies):
                    passed, report = subject.run(SHA, REF, 3600)
                self.assertFalse(passed, report)
                self.assertEqual(clock.now, 60)
                self.assertEqual(github.reruns, [100])
                self.assertEqual(github.cancelled, [100] if 5 in readable else [])
                if 5 not in readable:
                    self.assertIn("Bridge error: network unavailable", report)

    def test_a_rerun_needs_the_time_for_what_is_missing(self):
        # A refused shard needs a shard; a refused build needs the build and the shards.
        shard, build = "allocation_without_annotation", "allocation_with_capacity_annotation"
        for case, minutes, reruns in ((shard, 29, []), (shard, 31, [100]), (build, 60, []), (build, 66, [100])):
            with self.subTest(case=case, minutes=minutes):
                github = self.Recovering(case)
                passed, report, _, _ = run_bridge(github, timeout=minutes * 60)
                self.assertEqual((github.reruns, passed), (reruns, bool(reruns)))
                self.assertEqual(any(line.startswith("Cause: hosted runner allocation") for line in report),
                                 not reruns, report)

    def test_a_shard_refused_late_in_a_slow_run_still_gets_its_rerun_on_the_polling_runner(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".forgejo/workflows/macos-pr-check.yml").read_text())
        step = next(s for s in workflow["jobs"]["bridge"]["steps"] if "MAX_WAIT_MINUTES" in s.get("env", {}))
        waits = [int(n) for n in re.findall(r"'(\d+)'", step["env"]["MAX_WAIT_MINUTES"])]
        # GitHub run 50960210406 had taken 62 minutes when its last shard ended; queue,
        # shard and aggregate come on top.
        self.assertGreaterEqual(max(waits), 62 + 15 + bridge.SHARD_RERUN_MINUTES)
        self.assertLess(max(waits), workflow["jobs"]["bridge"]["timeout-minutes"])
        self.assertEqual(min(waits), bridge.DEFAULT_MAX_TIMEOUT_MINUTES)

    def test_unreadable_answers_after_the_request_do_not_lose_the_rerun(self):
        class Flaky(self.Recovering):
            unreadable = 2

            def run(self, run_id):
                if self.reruns and self.unreadable:
                    self.unreadable -= 1
                    raise bridge.BridgeError("GitHub GET run answered 502")
                return super().run(run_id)

        passed, report, _, _ = run_bridge(Flaky())
        self.assertTrue(passed, report)

    class TwoAttempts(Recovering):
        """The artifacts of GitHub run 51423648583, whose second attempt got the lower id."""

        old = {"id": 17705586356, "created_at": "2026-12-23T20:39:00Z", "archive_download_url": "old"}
        new = {"id": 17705271015, "created_at": "2026-12-23T20:40:44Z", "archive_download_url": "new"}
        published = (old, new)

        def _current(self):
            started = "2026-12-23T20:39:19Z" if self.reruns else "2026-12-23T19:51:29Z"
            return {**super()._current(), "run_started_at": started}

        def artifacts(self, run_id):
            return [{"name": f"macos-player-{SHA}-100", "expired": False, **artifact}
                    for artifact in self.published]

        def download(self, url):
            return artifact_zip(url.encode())

    def test_an_older_attempts_artifact_does_not_replace_the_new_one(self):
        for order in ((self.TwoAttempts.old, self.TwoAttempts.new), (self.TwoAttempts.new, self.TwoAttempts.old)):
            github = self.TwoAttempts()
            github.published = order
            with tempfile.TemporaryDirectory() as folder:
                passed, report, _, _ = run_bridge(github, download_dir=folder)
                self.assertTrue(passed, report)
                self.assertEqual((Path(folder) / "ok-player-macos-arm64.zip").read_bytes(), b"new")

    def test_an_older_attempts_artifact_does_not_stand_in_for_a_missing_one(self):
        github = self.TwoAttempts()
        github.published = (self.TwoAttempts.old,)
        with tempfile.TemporaryDirectory() as folder:
            passed, report, _, _ = run_bridge(github, download_dir=folder)
            self.assertFalse(passed)
            self.assertEqual(os.listdir(folder), [])
        self.assertIn("The run's last attempt published no macOS artifact; "
                      "the one of an earlier attempt does not count.", report)

    def test_a_build_or_test_failure_is_never_run_again(self):
        for case in ("build_failure", "artifact_upload_failure_after_build_ran", "bridge_deadline_while_queued"):
            github = RecordedGitHub(case)
            self.assertFalse(run_bridge(github)[0])
            self.assertEqual(github.reruns, [], case)


class BrokenConnectionTests(unittest.TestCase):
    """One broken connection to GitHub must not cancel an hour of Mac work."""

    def get(self, outcomes):
        class Response(io.BytesIO):
            def read(self, *args):
                if isinstance(outcome, Exception):
                    raise outcome
                return super().read(*args)

        def urlopen(request, timeout):
            nonlocal outcome
            outcome = remaining.pop(0)
            if isinstance(outcome, urllib.error.URLError):
                raise outcome
            return Response(b'{"id": 100}')

        outcome, remaining = None, list(outcomes)
        with mock.patch.object(bridge.urllib.request, "urlopen", urlopen), \
                mock.patch.object(bridge.time, "sleep"):
            return bridge.GitHub("o/r", "token").run(100), len(remaining)

    def test_a_connection_that_breaks_is_retried(self):
        for error in (ConnectionResetError(104, "Connection reset by peer"),
                      http.client.RemoteDisconnected("closed without response"),
                      http.client.IncompleteRead(b"{"),
                      TimeoutError("timed out"),
                      urllib.error.URLError("no route"),
                      urllib.error.HTTPError("u", 502, "bad gateway", {}, None)):
            self.assertEqual(self.get([error, error, error, None]), ({"id": 100}, 0), error)

    def test_a_connection_that_stays_broken_is_a_bridge_error(self):
        with self.assertRaisesRegex(bridge.BridgeError, "reset by peer"):
            self.get([ConnectionResetError(104, "Connection reset by peer")] * 4)

    def test_a_connection_that_breaks_while_posting_the_status_does_not_end_the_bridge(self):
        for error in (ConnectionResetError(104, "reset"), http.client.RemoteDisconnected("closed")):
            with mock.patch.object(bridge.urllib.request, "urlopen", side_effect=error), \
                    mock.patch.object(bridge.sys, "stderr", io.StringIO()) as stderr:
                bridge.Forgejo("https://git.example", "o/r", "token").status(SHA, "success", "done")
            self.assertIn("could not post the Forgejo status", stderr.getvalue())

    def test_a_refusal_is_not_retried(self):
        refusal = urllib.error.HTTPError("u", 403, "forbidden", {}, None)
        with self.assertRaisesRegex(bridge.BridgeError, "answered 403"):
            self.get([refusal, None])


class RunLookupTests(unittest.TestCase):
    """GitHub's filtered run lists can miss a run that its plain list already shows."""

    def test_a_new_run_is_found_while_the_filtered_lists_lag(self):
        def listed(run_id, **changes):
            return {"id": run_id, "head_branch": REF, "head_sha": SHA, "event": "push",
                    "path": bridge.WORKFLOW_PATH, **changes}

        runs = [listed(5), listed(4, head_branch="mac-ci/pr-8"), listed(3, head_sha="b" * 40),
                listed(2, event="pull_request")]

        def urlopen(request, timeout):
            lagging = any(name in request.full_url for name in ("branch=", "event=", "head_sha="))
            return io.BytesIO(json.dumps({"workflow_runs": [] if lagging else runs}).encode())

        with mock.patch.object(bridge.urllib.request, "urlopen", urlopen):
            found = bridge.GitHub("o/r", "token").runs(REF, SHA)
        self.assertEqual([run["id"] for run in found], [5])


class CommandLineTests(unittest.TestCase):
    def run_script(self, *args, env_extra=None, cwd=None):
        env = {key: value for key, value in os.environ.items()
               if key not in ("MAC_CI_GITHUB_TOKEN", "GITHUB_STEP_SUMMARY")}
        env.update(env_extra or {})
        return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True, text=True,
                              env=env, cwd=cwd)

    def test_missing_token_fails_before_pushing_anything(self):
        with tempfile.TemporaryDirectory() as scratch:
            summary = Path(scratch, "summary.md")
            result = self.run_script("run", "--sha", SHA, "--ref", REF, "--repo", scratch,
                                     "--remote", str(Path(scratch, "nowhere.git")), "--summary", str(summary))
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("MAC_CI_GITHUB_TOKEN is not set", result.stderr)
            self.assertIn("MAC_CI_GITHUB_TOKEN is not set", summary.read_text())

    def test_a_pull_request_from_a_fork_which_gets_no_secret_is_red(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".forgejo/workflows/macos-pr-check.yml").read_text())
        step, = [step for step in workflow["jobs"]["bridge"]["steps"] if "mac-ci-bridge.py run" in step.get("run", "")]
        self.assertNotIn("continue-on-error", step)
        env = {key: value for key, value in os.environ.items() if key != "GITHUB_STEP_SUMMARY"}
        env.update(MAC_CI_GITHUB_TOKEN="", EVENT_NAME="pull_request", PR_NUMBER="7", BRANCH="main", HEAD_SHA=SHA,
                   ACTIVE_MINUTES="1", MAX_WAIT_MINUTES="1", PYTHONDONTWRITEBYTECODE="1")
        result = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=ROOT, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("was not built", result.stderr)

    def test_bridge_branch_outside_mac_ci_is_refused(self):
        result = self.run_script("run", "--sha", SHA, "--ref", "main",
                                 env_extra={"MAC_CI_GITHUB_TOKEN": "unused"})
        self.assertEqual(result.returncode, 2)


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True,
                          text=True).stdout.strip()


def commit(repo, path, text):
    file = Path(repo, path)
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text)
    git(repo, "add", path)
    git(repo, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", path)
    return git(repo, "rev-parse", "HEAD")


class ScopeTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.repo = Path(self.scratch.name, "repo")
        self.repo.mkdir()
        git(self.repo, "init", "-q")
        self.base = commit(self.repo, "README.md", "base\n")

    def tearDown(self):
        self.scratch.cleanup()

    def relevant(self, head, base=None):
        output = Path(self.scratch.name, "output")
        output.write_text("")
        result = subprocess.run([sys.executable, str(SCRIPT), "scope", "--repo", str(self.repo),
                                 "--base", self.base if base is None else base, "--head", head,
                                 "--github-output", str(output)],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return output.read_text().strip()

    def test_docs_only_change_needs_no_mac_build(self):
        head = commit(self.repo, "docs/notes.md", "docs\n")
        self.assertEqual(self.relevant(head), "relevant=false")

    def test_shell_change_needs_a_mac_build(self):
        head = commit(self.repo, "macos/Sources/OKPlayerShell/Player.swift", "swift\n")
        self.assertEqual(self.relevant(head), "relevant=true")

    def test_a_file_moved_out_of_the_macos_build_needs_one(self):
        before = commit(self.repo, "macos/Sources/Player.swift", "swift\n" * 50)
        (self.repo / "docs").mkdir()
        git(self.repo, "mv", "macos/Sources/Player.swift", "docs/Player.swift")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "move")
        self.assertEqual(self.relevant(git(self.repo, "rev-parse", "HEAD"), base=before), "relevant=true")

    def test_a_name_that_git_would_quote_is_still_found(self):
        head = commit(self.repo, "macos/Sources/Плеер.swift", "swift\n")
        self.assertEqual(self.relevant(head), "relevant=true")

    def test_unknown_base_builds_to_be_safe(self):
        head = commit(self.repo, "docs/notes.md", "docs\n")
        self.assertEqual(self.relevant(head, base="f" * 40), "relevant=true")

    def test_run_without_a_base_builds(self):
        # A manual run passes an empty base; a new branch's push event the zero commit.
        head = commit(self.repo, "docs/notes.md", "docs\n")
        self.assertEqual(self.relevant(head, base=""), "relevant=true")
        self.assertEqual(self.relevant(head, base="0" * 40), "relevant=true")

    def test_push_compares_with_the_previous_tip(self):
        before = commit(self.repo, "macos/README.md", "mac\n")
        head = commit(self.repo, "docs/notes.md", "docs\n")
        self.assertEqual(self.relevant(head, base=before), "relevant=false")
        self.assertEqual(self.relevant(head, base=self.base), "relevant=true")

    def scope_of_a_push(self, head, before, runs, red=(), jobs=()):
        """What a push to main decides when GitHub lists these passed (branch, commit) runs."""
        def answer(github, method, path, body=None):
            if isinstance(runs, Exception):
                raise runs
            if path.endswith("/jobs?per_page=100"):
                return {"jobs": jobs}
            if "status=completed" in path:
                return {"workflow_runs": [{"id": 5, "head_branch": name, "head_sha": sha, "conclusion": "cancelled"}
                                          for name, sha in red]}
            self.assertIn("status=success", path)
            return {"workflow_runs": [{"head_branch": name, "head_sha": sha} for name, sha in runs]}

        output = Path(self.scratch.name, "output")
        output.write_text("")
        with mock.patch.object(bridge.GitHub, "_json", answer), mock.patch("builtins.print"), \
                mock.patch.dict(os.environ, {"MAC_CI_GITHUB_TOKEN": "unused"}):
            bridge.main(["bridge", "scope", "--repo", str(self.repo), "--base", before, "--head", head,
                         "--built-ref", "mac-ci/main", "--github-output", str(output)])
        return output.read_text().strip()

    def test_push_is_compared_with_the_last_commit_of_main_that_a_mac_built(self):
        shared = commit(self.repo, "rust/crates/okp-core/src/lib.rs", "shared\n")
        before = commit(self.repo, "src/OkPlayer.App/App.xaml.cs", "windows\n")
        head = commit(self.repo, "src/OkPlayer.App/Main.cs", "windows\n")
        # The previous tip passed without a build, so the shared change never reached a Mac.
        main = [(f"mac-ci/main-from-{self.base}", self.base)]
        self.assertEqual(self.scope_of_a_push(head, before, main), "relevant=true")
        self.assertEqual(self.scope_of_a_push(head, before, [("mac-ci/main", shared), *main]), "relevant=false")

    def test_a_build_that_passed_without_all_its_macs_counts_for_a_push(self):
        shared = commit(self.repo, "rust/crates/okp-core/src/lib.rs", "shared\n")
        head = commit(self.repo, "docs/notes.md", "docs\n")
        main = [(f"mac-ci/main-from-{self.base}", self.base)]
        red = [(f"mac-ci/main-from-{self.base}", shared)]
        for aggregate, answer in (("success", "relevant=false"), ("failure", "relevant=true")):
            jobs = settled_jobs(aggregate, helper="cancelled")
            self.assertEqual(self.scope_of_a_push(head, shared, main, red, jobs), answer)
        # Another branch's run says nothing about main.
        other = [(f"mac-ci/pr-7-from-{self.base}", shared)]
        self.assertEqual(self.scope_of_a_push(head, shared, main, other, settled_jobs("success")), "relevant=true")

    def test_a_push_counts_only_whole_builds_of_main(self):
        shared = commit(self.repo, "rust/crates/okp-core/src/lib.rs", "shared\n")
        head = commit(self.repo, "docs/notes.md", "docs\n")
        for runs in ([], bridge.BridgeError("GitHub answered 502"),
                     [(f"mac-ci/verify/welcome-return/{'0' * 32}-from-{self.base}", shared)],
                     [(f"mac-ci/pr-7-from-{self.base}", shared)],
                     [("mac-ci/main", "f" * 40)]):
            with self.subTest(runs=runs):
                self.assertEqual(self.scope_of_a_push(head, shared, runs), "relevant=true")

    def test_path_set(self):
        needs = [
            "macos/Helpers/okp-jellyfin-keychain.signed", "scripts/build-macos-jellyfin-keychain.sh",
            "scripts/tests/macos-beta-publisher.Tests.py",
            "macos/Package.swift", "scripts/build-macos-preview.sh", "scripts/generate-macos-icon.py",
            "scripts/macos-signing-identity.sh", "scripts/tests/macos-signing-identity.Tests.sh",
            "scripts/mac-ci-bridge.py", "brand/palette.json",
            "rust/Cargo.lock", "rust/crates/okp-session/src/lib.rs", "rust/crates/okp-ffi/src/live.rs",
            "rust/crates/okp-mpv/src/player.rs", "rust/crates/okp-core/src/branding.rs", "rust/crates/okp-pairing/src/lib.rs",
            ".github/workflows/macos-player-preview.yml", ".forgejo/workflows/macos-pr-check.yml",
            ".github/actions/verify-macos-part/action.yml", ".github/actions/claim-macos-part/action.yml",
            ".github/actions/store-macos-evidence/action.yml", "scripts/macos-unit-tests.sh",
            # Read by the verification, by the Swift and Rust tests and by okp-core's signed updates.
            "scripts/verify-jellyfin-hover.py", "scripts/verify-jellyfin-history.py",
            "scripts/tests/serve-fake-jellyfin.py", "rust/crates/okp-test-fixtures/src/lib.rs",
            "rust/crates/okp-remote-check/src/phone.rs",
            "rust/packaging/linux/ok-player-archive-keyring.asc",
            "tests/OkPlayer.IntegrationTests/fixtures/subtest.srt",
        ]
        skips = [
            "docs/qa-records/x.md", "scripts/generate-chrome-icons.py", "rust/crates/okp-linux-gtk/src/main.rs",
            "src/OkPlayer.App/App.xaml.cs", ".github/workflows/rust.yml",
            # Both run on Linux in the Rust job, not in the Mac build.
            "scripts/tests/macos-bundle.Tests.py", "scripts/tests/mac-ci-bridge.Tests.py",
        ]
        self.assertEqual(bridge.macos_relevant(needs), needs)
        self.assertEqual(bridge.macos_relevant(skips), [])

    def test_github_workflow_triggers_on_the_same_paths(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        triggers = workflow.get("on", workflow.get(True))
        self.assertEqual(set(triggers["pull_request"]["paths"]), set(bridge.MACOS_PATHS))
        self.assertEqual(triggers["push"]["branches"], ["mac-ci/**"])


class GitRemoteTests(unittest.TestCase):
    def test_branch_is_deleted_only_while_it_still_points_at_the_bridged_commit(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo, mirror = Path(scratch, "repo"), Path(scratch, "mirror.git")
            repo.mkdir()
            git(repo, "init", "-q")
            first = commit(repo, "a.txt", "1\n")
            second = commit(repo, "a.txt", "2\n")
            subprocess.run(["git", "init", "-q", "--bare", str(mirror)], check=True)
            remote = bridge.GitRemote(str(repo), str(mirror))
            remote.push(first, REF)
            self.assertEqual(remote.sha_of(REF), first)
            remote.push(second, REF)
            self.assertFalse(remote.delete_if_at(REF, first))
            self.assertEqual(remote.sha_of(REF), second)
            self.assertTrue(remote.delete_if_at(REF, second))
            self.assertIsNone(remote.sha_of(REF))

    def test_the_branch_names_the_commit_of_main_the_build_stands_on(self):
        with tempfile.TemporaryDirectory() as scratch:
            repo = Path(scratch)
            git(repo, "init", "-q", "-b", "trunk")
            base = commit(repo, "a.txt", "1\n")
            repair = commit(repo, "b.txt", "1\n")
            git(repo, "checkout", "-q", "-B", "main", base)
            newer = commit(repo, "a.txt", "2\n")
            named = [bridge.with_base(REF, str(repo), "main", sha) for sha in (repair, base, newer)]
            self.assertEqual(named, [f"{REF}-from-{sha}" for sha in (base, base, newer)])
            for ref in named:
                self.assertRegex(ref, bridge.BRIDGE_REF)
            with self.assertRaisesRegex(bridge.BridgeError, "fetch main"):
                bridge.with_base(REF, str(repo), "origin/main", repair)


class KilledBridgeTests(unittest.TestCase):
    """A Forgejo runner cancels a job by killing the step's process group with SIGKILL."""

    def cancelled_after_kill(self, listed_before_kill):
        """Kill a real bridge like the runner does; the GitHub runs that then get cancelled."""
        cancelled, asked, killed = [], threading.Event(), threading.Event()
        listing = threading.Event()

        class GitHubServer(http.server.BaseHTTPRequestHandler):
            lists = 0

            def answer(self, body):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            def do_GET(self):
                run = {"id": 100, "status": "completed" if cancelled else "in_progress",
                       "conclusion": "cancelled" if cancelled else None, "head_branch": ref,
                       "head_sha": sha, "event": "push", "html_url": "https://github.example/runs/100"}
                if "/workflows/" in self.path:
                    GitHubServer.lists += 1
                    pushed = GitHubServer.lists > 1
                    self.answer({"workflow_runs": [run] if pushed and (listed_before_kill or killed.is_set()) else []})
                    if pushed:
                        listing.set()
                elif self.path.endswith("/jobs?per_page=100"):
                    self.answer({"jobs": []})
                    asked.set()
                else:
                    self.answer(run)

            def do_POST(self):
                cancelled.append(self.path)
                self.answer({})

            def log_message(self, *args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), GitHubServer)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        with tempfile.TemporaryDirectory() as scratch:
            repo, mirror = Path(scratch, "repo"), Path(scratch, "mirror.git")
            repo.mkdir()
            git(repo, "init", "-q")
            sha = commit(repo, "a.txt", "1\n")
            ref = f"{REF}-from-{sha}"
            subprocess.run(["git", "init", "-q", "--bare", str(mirror)], check=True)
            process = subprocess.Popen(
                [sys.executable, str(SCRIPT), "run", "--sha", sha, "--ref", REF, "--repo", str(repo),
                 "--main", sha, "--remote", str(mirror), "--poll-seconds", "1",
                 "--github-api", f"http://127.0.0.1:{server.server_port}"],
                env={**os.environ, "MAC_CI_GITHUB_TOKEN": "unused"},
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
            try:
                self.assertTrue((asked if listed_before_kill else listing).wait(30))
            finally:
                os.killpg(process.pid, signal.SIGKILL)
                killed.set()
            # The runner waits for the step's output to close before it ends the job.
            process.communicate(timeout=10)
            deadline = time.monotonic() + 20
            while not cancelled and time.monotonic() < deadline:
                time.sleep(0.05)
        return cancelled

    def test_the_github_run_of_a_killed_bridge_is_cancelled(self):
        for listed_before_kill in (True, False):
            with self.subTest(listed_before_kill=listed_before_kill):
                self.assertEqual(self.cancelled_after_kill(listed_before_kill),
                                 ["/repos/BeFeast/ok-player/actions/runs/100/cancel"])

    def test_the_guard_leaves_a_finished_run_alone(self):
        told = []
        clock = Clock()
        subject = bridge.Bridge(FakeGitHub([("completed", "success")], artifact_zip()), FakeRemote(),
                                out=lambda line: None, sleep=clock.sleep, clock=clock,
                                tell_guard=lambda **facts: told.append(json.dumps(facts)))
        self.assertTrue(subject.run(SHA, REF, 3600)[0])
        args = mock.Mock(github_repo="o/r", github_api="unused", sha=SHA)
        with mock.patch.object(bridge.GitHub, "_json", side_effect=AssertionError("asked GitHub")):
            self.assertEqual(bridge.release(args, told, sleep=clock.sleep), 0)

    def test_the_guard_pins_its_own_run_id_and_ignores_a_later_run_for_the_same_sha(self):
        args = mock.Mock(github_repo="o/r", github_api="unused", sha=SHA)
        told = [json.dumps({"ref": REF, "known": [50]})]
        cancelled = []
        polls = {"runs": 0, "run": 0}

        def fake_runs(self, ref, sha):
            polls["runs"] += 1
            if polls["runs"] == 1:
                return [
                    {"id": 50, "status": "completed", "created_at": "2026-12-28T11:50:00Z"},
                    {"id": 100, "status": "queued", "created_at": "2026-12-28T11:57:00Z"},
                ]
            # If release re-listed by SHA on poll 2, it would see newer run 200 and cancel it.
            return [
                {"id": 50, "status": "completed", "created_at": "2026-12-28T11:50:00Z"},
                {"id": 100, "status": "completed", "created_at": "2026-12-28T11:57:00Z"},
                {"id": 200, "status": "in_progress", "created_at": "2026-12-28T11:57:32Z"},
            ]

        def fake_run(self, run_id):
            if run_id != 100:
                raise AssertionError(f"unexpected run_id {run_id}")
            polls["run"] += 1
            return {"id": 100, "status": "completed"}

        died_at = calendar.timegm(time.strptime("2026-12-28T11:57:06Z", "%Y-%m-%dT%H:%M:%SZ"))
        with mock.patch.object(bridge.GitHub, "runs", fake_runs), \
                mock.patch.object(bridge.GitHub, "run", fake_run), \
                mock.patch.object(bridge.GitHub, "cancel", lambda _self, run_id: cancelled.append(run_id)):
            self.assertEqual(bridge.release(args, told, sleep=lambda _s: None, utcnow=lambda: died_at), 0)
        self.assertEqual(cancelled, [100])
        self.assertEqual(polls["runs"], 1)
        self.assertEqual(polls["run"], 2)

    def test_the_guard_ignores_a_newer_bridges_run_when_killed_before_its_own_push(self):
        args = mock.Mock(github_repo="o/r", github_api="unused", sha=SHA)
        told = [json.dumps({"ref": REF, "known": [50]})]
        cancelled = []

        def fake_runs(self, ref, sha):
            # Only a later bridge's run exists, created 30s after this bridge died.
            return [
                {"id": 50, "status": "completed", "created_at": "2026-12-28T11:50:00Z"},
                {"id": 200, "status": "in_progress", "created_at": "2026-12-28T11:57:36Z"},
            ]

        died_at = calendar.timegm(time.strptime("2026-12-28T11:57:06Z", "%Y-%m-%dT%H:%M:%SZ"))
        with mock.patch.object(bridge.GitHub, "runs", fake_runs), \
                mock.patch.object(bridge.GitHub, "cancel", lambda _self, run_id: cancelled.append(run_id)):
            self.assertEqual(bridge.release(args, told, sleep=lambda _s: None, utcnow=lambda: died_at), 1)
        self.assertEqual(cancelled, [])

    def test_the_guard_picks_the_earliest_unknown_run_when_a_newer_run_already_exists(self):
        args = mock.Mock(github_repo="o/r", github_api="unused", sha=SHA)
        told = [json.dumps({"ref": REF, "known": [50]})]
        cancelled = []

        def fake_runs(self, ref, sha):
            # Run 100 (this bridge's run) is already completed; run 200 belongs to a newer bridge.
            return [
                {"id": 50, "status": "completed", "created_at": "2026-12-28T11:50:00Z"},
                {"id": 100, "status": "completed", "created_at": "2026-12-28T11:57:00Z"},
                {"id": 200, "status": "in_progress", "created_at": "2026-12-28T11:57:10Z"},
            ]

        def fake_run(self, run_id):
            if run_id != 100:
                raise AssertionError(f"touched another bridge's run {run_id}")
            return {"id": 100, "status": "completed"}

        died_at = calendar.timegm(time.strptime("2026-12-28T11:57:06Z", "%Y-%m-%dT%H:%M:%SZ"))
        with mock.patch.object(bridge.GitHub, "runs", fake_runs), \
                mock.patch.object(bridge.GitHub, "run", fake_run), \
                mock.patch.object(bridge.GitHub, "cancel", lambda _self, run_id: cancelled.append(run_id)):
            self.assertEqual(bridge.release(args, told, sleep=lambda _s: None, utcnow=lambda: died_at), 0)
        self.assertEqual(cancelled, [])

    def test_macos_pr_check_splits_bridge_polling_from_signed_beta_publication(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".forgejo/workflows/macos-pr-check.yml").read_text())
        bridge_job = workflow["jobs"]["bridge"]
        check_job = workflow["jobs"]["publisher-check"]
        publish_job = workflow["jobs"]["publish-beta"]

        # Bridge uses the polling runner on workflow_dispatch too (no exclusion of workflow_dispatch).
        self.assertIn("vars.MAC_CI_BRIDGE_RUNNER", bridge_job["runs-on"])
        self.assertNotIn("workflow_dispatch", bridge_job["runs-on"])
        for job_name, job_obj in (("bridge", bridge_job), ("publisher-check", check_job)):
            text = str(job_obj)
            for secret in ("OKP_GPG_PRIVATE_KEY", "OKP_GPG_PASSPHRASE",
                           "R2_ENDPOINT", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"):
                self.assertNotIn(secret, text, f"{job_name} job must not receive {secret}")
        for secret in ("OKP_GPG_PRIVATE_KEY", "OKP_GPG_PASSPHRASE",
                       "R2_ENDPOINT", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"):
            self.assertIn(secret, str(publish_job), f"publish-beta job must receive {secret}")

        # Publish job runs only on workflow_dispatch of main with beta_source, on ubuntu-latest,
        # after both publisher-check and bridge succeed.
        self.assertEqual(publish_job["needs"], ["publisher-check", "bridge"])
        self.assertEqual(publish_job["runs-on"], "ubuntu-latest")
        self.assertEqual(check_job["runs-on"], "ubuntu-latest")
        self.assertIn("workflow_dispatch", publish_job["if"])
        self.assertIn("refs/heads/main", publish_job["if"])
        self.assertIn("inputs.beta_source != ''", publish_job["if"])
        self.assertIn("needs.bridge.outputs.relevant == 'true'", publish_job["if"])

        # Uploaded and downloaded artifact names match.
        upload = next(s for s in bridge_job["steps"] if "upload-artifact@" in s.get("uses", ""))
        download = next(s for s in publish_job["steps"] if "download-artifact@" in s.get("uses", ""))
        self.assertEqual(upload["with"]["name"], download["with"]["name"])


class DeadlineAndProgressTests(unittest.TestCase):
    """#1154: collect long progressing runs with queue gaps, cancel stalled runs within a bound."""

    def test_long_progressing_run_with_shard_queue_time_is_collected_without_premature_cancellation(self):
        clock = Clock()

        class TimelineGitHub(FakeGitHub):
            def __init__(self):
                super().__init__([("queued", None)], artifact_zip())

            def _state_and_jobs(self):
                t = clock.now
                if t < 15 * 60:
                    step_idx = int(t // 180) + 1
                    steps = [{"name": f"build-step-{i}", "status": "completed", "conclusion": "success"}
                             for i in range(1, step_idx)]
                    steps.append({"name": f"build-step-{step_idx}", "status": "in_progress", "conclusion": None})
                    return ("in_progress", None), [
                        {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "in_progress", "conclusion": None, "runner_id": 10, "steps": steps},
                    ]
                if t < 40 * 60:
                    # 25 minutes of pure shard queue time after build succeeded.
                    return ("in_progress", None), [
                        {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "completed", "conclusion": "success", "runner_id": 10,
                         "steps": [{"name": "Build app", "status": "completed", "conclusion": "success"}]},
                        {"id": 2, "name": "Verify relocated ZIP at 2× (shard 1/3)",
                         "status": "queued", "conclusion": None, "runner_id": 0, "steps": []},
                        {"id": 3, "name": "Verify relocated ZIP at 2× (shard 2/3)",
                         "status": "queued", "conclusion": None, "runner_id": 0, "steps": []},
                        {"id": 4, "name": "Verify relocated ZIP at 2× (shard 3/3)",
                         "status": "queued", "conclusion": None, "runner_id": 0, "steps": []},
                    ]
                if t < 62 * 60:
                    step_idx = int((t - 40 * 60) // 300) + 1
                    steps = [{"name": f"shard-step-{i}", "status": "completed", "conclusion": "success"}
                             for i in range(1, step_idx)]
                    steps.append({"name": f"shard-step-{step_idx}", "status": "in_progress", "conclusion": None})
                    return ("in_progress", None), [
                        {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "completed", "conclusion": "success", "runner_id": 10,
                         "steps": [{"name": "Build app", "status": "completed", "conclusion": "success"}]},
                        {"id": 2, "name": "Verify relocated ZIP at 2× (shard 1/3)",
                         "status": "in_progress", "conclusion": None, "runner_id": 21, "steps": steps},
                        {"id": 3, "name": "Verify relocated ZIP at 2× (shard 2/3)",
                         "status": "completed", "conclusion": "success", "runner_id": 22,
                         "steps": [{"name": "Run shard", "status": "completed", "conclusion": "success"}]},
                        {"id": 4, "name": "Verify relocated ZIP at 2× (shard 3/3)",
                         "status": "completed", "conclusion": "success", "runner_id": 23,
                         "steps": [{"name": "Run shard", "status": "completed", "conclusion": "success"}]},
                    ]
                if t < 64 * 60:
                    return ("in_progress", None), [
                        {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "completed", "conclusion": "success", "runner_id": 10, "steps": []},
                        {"id": 2, "name": "Verify relocated ZIP at 2× (shard 1/3)",
                         "status": "completed", "conclusion": "success", "runner_id": 21, "steps": []},
                        {"id": 5, "name": "Aggregate macOS build and verification",
                         "status": "in_progress", "conclusion": None, "runner_id": 30,
                         "steps": [{"name": "Merge evidence", "status": "in_progress", "conclusion": None}]},
                    ]
                return ("completed", "success"), [
                    {"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                     "status": "completed", "conclusion": "success", "runner_id": 10, "steps": []},
                    {"id": 5, "name": "Aggregate macOS build and verification",
                     "status": "completed", "conclusion": "success", "runner_id": 30, "steps": []},
                ]

            def _current(self):
                (status, conclusion), _ = self._state_and_jobs()
                run = self._run(100, status, conclusion)
                run["head_sha"] = SHA
                return run

            def jobs(self, run_id):
                _, jobs = self._state_and_jobs()
                return jobs

        github, remote, lines = TimelineGitHub(), FakeRemote(), []
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        # Active budget is 60 min, hard wall-clock ceiling is 82 min, stall limit is 35 min.
        # Total wall-clock is 64 min (> 60 min), but active execution is only 39 min.
        passed, report = subject.run(SHA, REF, 60 * 60, max_timeout_seconds=82 * 60,
                                     stall_timeout_seconds=35 * 60)
        self.assertTrue(passed, report)
        self.assertEqual(github.cancelled, [])
        self.assertIn("Conclusion: success", report)
        self.assertGreaterEqual(clock.now, 64 * 60)
        self.assertNotIn(REF, remote.refs)

    def test_stalled_queued_run_is_cancelled_at_stall_deadline(self):
        clock = Clock()

        class QueuedForeverGitHub(FakeGitHub):
            def jobs(self, run_id):
                return [{"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "queued", "conclusion": None, "runner_id": 0, "steps": []}]

        github, remote, lines = QueuedForeverGitHub([("queued", None)]), FakeRemote(), []
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 75 * 60, max_timeout_seconds=82 * 60,
                                     stall_timeout_seconds=35 * 60)
        self.assertFalse(passed)
        self.assertEqual(github.cancelled, [100])
        self.assertIn("Conclusion: timed out (bridge deadline)", report)
        self.assertTrue(any("no job or step progress" in line for line in report), report)
        # Cancelled at ~35 min stall limit, well before the 82 min hard ceiling.
        self.assertLess(clock.now, 40 * 60)

    def test_stalled_in_progress_run_is_cancelled_at_stall_deadline(self):
        clock = Clock()

        class HungStepGitHub(FakeGitHub):
            def jobs(self, run_id):
                if clock.now < 60:
                    return [{"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                             "status": "in_progress", "conclusion": None, "runner_id": 10,
                             "steps": [{"name": "Set up job", "status": "in_progress", "conclusion": None}]}]
                return [{"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "in_progress", "conclusion": None, "runner_id": 10,
                         "steps": [{"name": "Set up job", "status": "completed", "conclusion": "success"},
                                   {"name": "Build app", "status": "in_progress", "conclusion": None}]}]

        github, remote, lines = HungStepGitHub([("in_progress", None)]), FakeRemote(), []
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 75 * 60, max_timeout_seconds=82 * 60,
                                     stall_timeout_seconds=35 * 60)
        self.assertFalse(passed)
        self.assertEqual(github.cancelled, [100])
        self.assertIn("Conclusion: timed out (bridge deadline)", report)
        self.assertTrue(any("no job or step progress" in line for line in report), report)
        self.assertLess(clock.now, 40 * 60)

    def test_continuously_changing_runaway_run_is_cancelled_at_hard_wall_clock_cap(self):
        clock = Clock()

        class RunawayGitHub(FakeGitHub):
            def jobs(self, run_id):
                step_num = int(clock.now // 300) + 1
                return [{"id": 1, "name": "Build Apple Silicon app (GitHub-hosted)",
                         "status": "in_progress", "conclusion": None, "runner_id": 10,
                         "steps": [{"name": f"step-{step_num}", "status": "in_progress", "conclusion": None}]}]

        github, remote, lines = RunawayGitHub([("in_progress", None)]), FakeRemote(), []
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 90 * 60, max_timeout_seconds=82 * 60,
                                     stall_timeout_seconds=35 * 60)
        self.assertFalse(passed)
        self.assertEqual(github.cancelled, [100])
        self.assertIn("Conclusion: timed out (bridge deadline)", report)
        self.assertTrue(any("wall-clock limit" in line for line in report), report)
        self.assertLess(clock.now, 84 * 60)

    def test_stall_counts_only_intervals_with_readable_jobs(self):
        for outage in ["jobs", "run"]:
            with self.subTest(outage=outage):
                clock = Clock()

                class Interrupted(FakeGitHub):
                    def run(self, run_id):
                        if outage == "run" and 90 <= clock.now < 300:
                            raise bridge.BridgeError("network unavailable", transient=True)
                        return super().run(run_id)

                    def jobs(self, run_id):
                        if outage == "jobs" and 90 <= clock.now < 300:
                            raise bridge.BridgeError("GitHub GET jobs answered 502")
                        return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress"}]

                github = Interrupted([("in_progress", None)])
                subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep,
                                        clock=clock, poll_seconds=30, max_backoff_seconds=30)
                passed, report = subject.run(SHA, REF, 600, stall_timeout_seconds=120)
                self.assertFalse(passed, report)
                self.assertTrue(any("no job or step progress" in line for line in report), report)
                # One minute observed before the gap, then another after recovery.
                self.assertEqual(clock.now, 360)
                self.assertEqual(github.cancelled, [100])

    def test_unreadable_jobs_still_reach_the_original_wall_deadline(self):
        clock = Clock()
        github = FakeGitHub([("queued", None)], start_after=4)
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None,
                                sleep=clock.sleep, clock=clock, poll_seconds=30)
        with mock.patch.object(github, "jobs", side_effect=bridge.BridgeError("offline", transient=True)):
            passed, report = subject.run(SHA, REF, 180, stall_timeout_seconds=60)
        self.assertFalse(passed, report)
        self.assertIn("Bridge error: offline", report)
        self.assertEqual(clock.now, 180, "the initial search uses 30s of the budget")
        self.assertEqual(github.cancelled, [], "a later bridge can adopt the run")

    def test_search_for_a_new_run_is_bounded_by_the_wall_deadline(self):
        clock = Clock()
        github = FakeGitHub([("queued", None)], start_after=100)
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep, clock=clock)
        passed, report = subject.run(SHA, REF, 25)
        self.assertFalse(passed, report)
        self.assertEqual(clock.now, 25)

    def test_exact_revision_mismatch_in_run_or_artifact_is_rejected(self):
        wrong_sha = "b" * 40

        class WrongHeadShaGitHub(FakeGitHub):
            def run(self, run_id):
                result = super().run(run_id)
                result["head_sha"] = wrong_sha
                return result

        github = WrongHeadShaGitHub([("in_progress", None), ("completed", "success")], artifact_zip())
        passed, report, _, _ = run_bridge(github)
        self.assertFalse(passed)
        self.assertTrue(any("expected" in line for line in report), report)

        # Also verify source-sha.txt inside the artifact is checked when present.
        buffer = io.BytesIO()
        archive = b"app bytes"
        digest = hashlib.sha256(archive).hexdigest()
        with zipfile.ZipFile(buffer, "w") as bundle:
            bundle.writestr("ok-player-macos-arm64.zip", archive)
            bundle.writestr("SHA256SUMS.txt", f"{digest}  ok-player-macos-arm64.zip\n")
            bundle.writestr("source-sha.txt", f"{wrong_sha}\n")
        github2 = FakeGitHub([("completed", "success")], buffer.getvalue())
        passed2, report2, _, _ = run_bridge(github2)
        self.assertFalse(passed2)
        self.assertTrue(any("source-sha.txt" in line for line in report2), report2)

    def test_workflow_and_bridge_timeout_budgets_fit_runner_ceiling(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")
        workflow = yaml.safe_load((ROOT / ".forgejo/workflows/macos-pr-check.yml").read_text())
        wf_timeout = workflow["jobs"]["bridge"]["timeout-minutes"]
        self.assertGreaterEqual(bridge.DEFAULT_ACTIVE_TIMEOUT_MINUTES, 75)
        self.assertGreater(bridge.DEFAULT_MAX_TIMEOUT_MINUTES, bridge.DEFAULT_ACTIVE_TIMEOUT_MINUTES)
        self.assertLessEqual(bridge.DEFAULT_MAX_TIMEOUT_MINUTES + 5, wf_timeout)
        self.assertLess(bridge.DEFAULT_STALL_TIMEOUT_MINUTES, bridge.DEFAULT_MAX_TIMEOUT_MINUTES)

        # The bridge must not give up on a run that every job limit on GitHub still allows.
        mirror = yaml.safe_load((ROOT / ".github/workflows/macos-player-preview.yml").read_text())
        build = mirror["jobs"]["build"]
        # What shows no progress is one step: the build, or a part of the verification.
        steps = [step["timeout-minutes"] for job in mirror["jobs"].values() for step in job["steps"]
                 if "timeout-minutes" in step]
        self.assertGreater(bridge.DEFAULT_STALL_TIMEOUT_MINUTES, max(steps))
        step = next(s for s in workflow["jobs"]["bridge"]["steps"] if "ACTIVE_MINUTES" in s.get("env", {}))
        self.assertIn('--timeout-minutes "$ACTIVE_MINUTES"', step["run"])
        (polling_active, active), (polling_wait, wait) = (
            [int(n) for n in re.findall(r"'(\d+)'", step["env"][name])]
            for name in ("ACTIVE_MINUTES", "MAX_WAIT_MINUTES"))
        # Helpers and the aggregate run beside the build Mac or add a minute to it.
        self.assertGreaterEqual(polling_active, build["timeout-minutes"])
        self.assertLess(polling_active, polling_wait)
        self.assertEqual((active, wait),
                         (bridge.DEFAULT_ACTIVE_TIMEOUT_MINUTES, bridge.DEFAULT_MAX_TIMEOUT_MINUTES))

    def test_a_slow_build_is_not_taken_for_a_stalled_one(self):
        # The build is one step that shows no progress. GitHub run 51283032373 was still in
        # it after 34 minutes, on a machine slower than usual.
        clock = Clock()

        class SlowBuildGitHub(FakeGitHub):
            def _current(self):
                self.states = [("completed", "success") if clock.now >= 45 * 60 else ("in_progress", None)]
                return super()._current()

            def jobs(self, run_id):
                return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress", "conclusion": None,
                         "runner_id": 10, "steps": [{"name": "Build app", "status": "in_progress",
                                                     "conclusion": None}]}]

        github, lines = SlowBuildGitHub([("in_progress", None)], artifact_zip()), []
        subject = bridge.Bridge(github, FakeRemote(), out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 90 * 60, max_timeout_seconds=140 * 60)
        self.assertTrue(passed, report)
        self.assertEqual(github.cancelled, [])


def beta_artifact_zip(*, sha=SHA, source_sha_txt=SHA, build="1925.42", channel="Beta",
                      signing_txt="mode=self-signed identity=C559D043379C4CB20AB2A1432B593E89AA7706A6\n",
                      version_txt=None, listed_checksum=None, extra_plist=None, include_plist=True):
    """Build a GitHub artifact ZIP containing a nested macOS app ZIP with Info.plist."""
    app_buf = io.BytesIO()
    with zipfile.ZipFile(app_buf, "w") as app_zip:
        if include_plist:
            info = {
                "CFBundleIdentifier": "uk.oklabs.ok-player",
                "CFBundleShortVersionString": "0.11.0",
                "CFBundleVersion": build,
                "OKPSourceSHA": sha,
                "OKPPackageKind": "ZIP preview",
                "OKPUpdateSigningMode": "self-signed",
            }
            if channel is not None:
                info["OKPReleaseChannel"] = channel
            if extra_plist:
                info.update(extra_plist)
            app_zip.writestr("OK Player.app/Contents/Info.plist", plistlib.dumps(info))
        app_zip.writestr("OK Player.app/Contents/MacOS/ok-player", b"binary")
    archive = app_buf.getvalue()
    digest = listed_checksum or hashlib.sha256(archive).hexdigest()
    bundle_buf = io.BytesIO()
    with zipfile.ZipFile(bundle_buf, "w") as bundle:
        bundle.writestr("ok-player-macos-arm64.zip", archive)
        bundle.writestr("SHA256SUMS.txt", f"{digest}  ok-player-macos-arm64.zip\n")
        if source_sha_txt is not None:
            bundle.writestr("source-sha.txt", f"{source_sha_txt}\n")
        if signing_txt is not None:
            bundle.writestr("signing.txt", signing_txt)
        if version_txt is not None:
            bundle.writestr("version.txt", version_txt)
        else:
            bundle.writestr("version.txt",
                            f"CFBundleShortVersionString=0.11.0 CFBundleVersion={build} OKPSourceSHA={sha}\n")
    return bundle_buf.getvalue()


class NetworkOutageBackoffTests(unittest.TestCase):
    """#1873: survive transient network outages with growing backoff, while failing fast on 401/403/404."""

    def test_five_minute_network_outage_during_wait_survives_with_growing_backoff(self):
        clock = Clock()
        sleeps = []

        def record_sleep(seconds):
            sleeps.append(seconds)
            clock.sleep(seconds)

        outage_start = 30.0
        outage_end = outage_start + 5 * 60.0  # 5-minute full network outage
        zip_bytes = artifact_zip()
        run_created = {"pushed": False}
        ref_with_base = f"{REF}-from-{'c' * 40}"

        class MockRemote(FakeRemote):
            def push(self, sha, ref):
                super().push(sha, ref)
                run_created["pushed"] = True

        def fake_urlopen(request, timeout=120):
            url = request.full_url
            if outage_start <= clock.now < outage_end and "/actions/runs/100" in url:
                raise urllib.error.URLError("Temporary failure in name resolution")
            if "/workflows/" in url and "/runs" in url:
                runs = []
                if run_created["pushed"]:
                    runs.append({
                        "id": 100, "status": "in_progress", "conclusion": None,
                        "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                        "run_attempt": 1, "html_url": "https://github.example/runs/100",
                    })
                return io.BytesIO(json.dumps({"workflow_runs": runs}).encode())
            if url.endswith("/actions/runs/100"):
                completed = clock.now >= outage_end
                return io.BytesIO(json.dumps({
                    "id": 100,
                    "status": "completed" if completed else "in_progress",
                    "conclusion": "success" if completed else None,
                    "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/100",
                }).encode())
            if "/actions/runs/100/jobs" in url:
                completed = clock.now >= outage_end
                return io.BytesIO(json.dumps({"jobs": [
                    {"id": 1, "name": bridge.BUILD_JOB,
                     "status": "completed" if completed else "in_progress",
                     "conclusion": "success" if completed else None, "runner_id": 10,
                     "steps": [{"name": "Build app", "status": "completed" if completed else "in_progress",
                                "conclusion": "success" if completed else None}]},
                ]}).encode())
            if "/actions/runs/100/artifacts" in url:
                return io.BytesIO(json.dumps({"artifacts": [
                    {"name": f"macos-player-{SHA}-100",
                     "archive_download_url": "https://github.example/artifacts/100.zip",
                     "expired": False},
                ]}).encode())
            if url == "https://github.example/artifacts/100.zip":
                return io.BytesIO(zip_bytes)
            raise AssertionError(f"unexpected HTTP call: {url}")

        remote = MockRemote()
        lines = []
        with mock.patch.object(bridge.urllib.request, "urlopen", fake_urlopen), \
                mock.patch.object(bridge.time, "sleep", clock.sleep):
            github = bridge.GitHub("o/r", "token")
            subject = bridge.Bridge(github, remote, out=lines.append, sleep=record_sleep, clock=clock,
                                    poll_seconds=30, start_timeout=300)
            passed, report = subject.run(SHA, ref_with_base, 75 * 60, max_timeout_seconds=82 * 60)

        self.assertTrue(passed, report)
        self.assertGreaterEqual(clock.now, outage_end)
        # Verify backoff delays grew during the outage (strictly larger than the base 30s poll).
        self.assertTrue(any(delay > 30 for delay in sleeps), f"expected growing backoff sleeps, got {sleeps}")
        self.assertIn("Conclusion: success", report)

    def test_consecutive_outage_survives_up_to_sixty_minutes_and_respects_job_deadline(self):
        # 58-minute outage survives (even past the 55-minute stall timeout) when job deadline allows.
        clock = Clock()
        outage_start = 30.0
        outage_end = outage_start + 58 * 60.0

        class LongOutageGitHub(FakeGitHub):
            def run(self, run_id):
                if outage_start <= clock.now < outage_end:
                    raise bridge.BridgeError("GitHub GET run failed: network unreachable", transient=True)
                if clock.now >= outage_end:
                    return {**self._run(100, "completed", "success"), "head_sha": SHA, "run_attempt": 1}
                return {**self._run(100, "in_progress", None), "head_sha": SHA, "run_attempt": 1}

            def jobs(self, run_id):
                if outage_start <= clock.now < outage_end:
                    raise bridge.BridgeError("GitHub GET jobs failed: network unreachable", transient=True)
                return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress", "conclusion": None,
                         "runner_id": 10, "steps": [{"name": "Build app", "status": "in_progress", "conclusion": None}]}]

        github = LongOutageGitHub([("in_progress", None)], artifact_zip())
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 145 * 60, max_timeout_seconds=150 * 60,
                                     stall_timeout_seconds=55 * 60)
        self.assertTrue(passed, report)
        self.assertEqual(github.cancelled, [])

        # Outage exceeding the >= 60-minute limit fails after at least 60 minutes.
        clock2 = Clock()

        class PermanentOutageGitHub(FakeGitHub):
            def run(self, run_id):
                raise bridge.BridgeError("GitHub GET run failed: network unreachable", transient=True)

            def jobs(self, run_id):
                return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress", "conclusion": None,
                         "runner_id": 10, "steps": []}]

        github2 = PermanentOutageGitHub([("in_progress", None)], artifact_zip())
        subject2 = bridge.Bridge(github2, FakeRemote(), out=lambda _: None, sleep=clock2.sleep, clock=clock2,
                                 poll_seconds=30, start_timeout=300)
        passed2, report2 = subject2.run(SHA, REF, 145 * 60, max_timeout_seconds=150 * 60,
                                        stall_timeout_seconds=55 * 60)
        self.assertFalse(passed2)
        self.assertGreaterEqual(clock2.now, 60 * 60)
        self.assertLess(clock2.now, 70 * 60)
        self.assertEqual(github2.cancelled, [], "a watcher network outage must not cancel the GitHub run")
        self.assertTrue(any("Bridge error:" in line for line in report2), report2)

        # Overall job deadline shorter than 60 minutes exits with a connection/outage error
        # WITHOUT cancelling the GitHub run, so the next rerun can adopt it.
        clock3 = Clock()
        github3 = PermanentOutageGitHub([("in_progress", None)], artifact_zip())
        subject3 = bridge.Bridge(github3, FakeRemote(), out=lambda _: None, sleep=clock3.sleep, clock=clock3,
                                 poll_seconds=30, start_timeout=300)
        passed3, report3 = subject3.run(SHA, REF, 20 * 60, max_timeout_seconds=20 * 60,
                                        stall_timeout_seconds=55 * 60)
        self.assertFalse(passed3)
        self.assertEqual(github3.cancelled, [], "timeout during outage must not cancel the GitHub run")
        self.assertTrue(any("Bridge error:" in line for line in report3), report3)
        self.assertLessEqual(clock3.now, 21 * 60)

    def test_outage_does_not_advance_active_elapsed_and_wall_timeout_does_not_cancel(self):
        # Active budget is 30m, wall-clock ceiling is 90m. Run executes actively for 10m,
        # then endures a 40m network outage (t=10m..50m), then runs actively for 15m more
        # (t=50m..65m). Total active time is 25m < 30m, so it must finish green.
        clock = Clock()

        class ActiveThenOutageGitHub(FakeGitHub):
            def run(self, run_id):
                if 10 * 60 <= clock.now < 50 * 60:
                    raise bridge.BridgeError("GitHub GET run failed: network down", transient=True)
                if clock.now >= 65 * 60:
                    return {**self._run(100, "completed", "success"), "head_sha": SHA, "run_attempt": 1}
                return {**self._run(100, "in_progress", None), "head_sha": SHA, "run_attempt": 1}

            def jobs(self, run_id):
                step = int(clock.now // 180) + 1
                return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress", "conclusion": None,
                         "runner_id": 10, "steps": [{"name": f"step-{step}", "status": "in_progress",
                                                     "conclusion": None}]}]

        github = ActiveThenOutageGitHub([("in_progress", None)], artifact_zip())
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 30 * 60, max_timeout_seconds=90 * 60,
                                     stall_timeout_seconds=55 * 60)
        self.assertTrue(passed, report)
        self.assertEqual(github.cancelled, [])

    def test_jobs_rate_limit_pauses_active_time_and_never_cancels_during_outage(self):
        for recovers in [True, False]:
            with self.subTest(recovers=recovers):
                clock = Clock()
                reads = []

                class LimitedJobs(FakeGitHub):
                    def run(self, run_id):
                        if recovers and clock.now >= 660:
                            return self._run(run_id, "completed", "success")
                        return super().run(run_id)

                    def jobs(self, run_id):
                        reads.append(clock.now)
                        if clock.now == 30 or (not recovers and clock.now > 30):
                            raise bridge.BridgeError("GitHub GET jobs answered 403", status_code=403,
                                                     transient=True, retry_after=600)
                        return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress"}]

                github = LimitedJobs([("in_progress", None)], artifact_zip())
                subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None,
                                        sleep=clock.sleep, clock=clock, poll_seconds=30)
                passed, report = subject.run(SHA, REF, 120, max_timeout_seconds=900,
                                             stall_timeout_seconds=120)
                self.assertEqual(reads, [0, 30, 630])
                self.assertEqual(passed, recovers, report)
                self.assertEqual(clock.now, 660 if recovers else 900)
                self.assertEqual(github.cancelled, [])
                if not recovers:
                    self.assertTrue(any("answered 403" in line for line in report), report)

    def test_rate_limit_403_is_transient_and_waits_at_least_indicated_time(self):
        cases = [
            ("retry_after_header", {"Retry-After": "95"}, b'{"message": "secondary limit"}', 95),
            ("ratelimit_remaining_zero", {"X-RateLimit-Remaining": "0", "X-RateLimit-Reset": "1120"},
             b'{"message": "API limit"}', 90),
            ("rate_limit_body", {}, b'{"message": "API rate limit exceeded for installation"}', 30),
        ]
        for label, headers, body, expected_min_wait in cases:
            with self.subTest(label=label):
                clock = Clock()
                sleeps = []
                ref_with_base = f"{REF}-from-{'c' * 40}"
                pushed = {"yes": False}
                run_calls = {"count": 0}
                cancelled = []
                zip_bytes = artifact_zip()

                def record_sleep(seconds):
                    sleeps.append(seconds)
                    clock.sleep(seconds)

                class TrackingRemote(FakeRemote):
                    def push(self, sha, ref):
                        super().push(sha, ref)
                        pushed["yes"] = True

                def fake_urlopen(request, timeout=120):
                    url = request.full_url
                    if "/workflows/" in url and "/runs" in url:
                        runs = []
                        if pushed["yes"]:
                            runs.append({
                                "id": 100, "status": "in_progress", "conclusion": None,
                                "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                                "run_attempt": 1, "html_url": "https://github.example/runs/100",
                            })
                        return io.BytesIO(json.dumps({"workflow_runs": runs}).encode())
                    if url.endswith("/actions/runs/100"):
                        run_calls["count"] += 1
                        if run_calls["count"] == 1:
                            raise urllib.error.HTTPError(url, 403, "Forbidden", dict(headers), io.BytesIO(body))
                        return io.BytesIO(json.dumps({
                            "id": 100, "status": "completed", "conclusion": "success",
                            "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                            "run_attempt": 1, "html_url": "https://github.example/runs/100",
                        }).encode())
                    if "/actions/runs/100/jobs" in url:
                        return io.BytesIO(json.dumps({"jobs": [
                            {"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress",
                             "conclusion": None, "runner_id": 10, "steps": []},
                        ]}).encode())
                    if "/actions/runs/100/artifacts" in url:
                        return io.BytesIO(json.dumps({"artifacts": [
                            {"name": f"macos-player-{SHA}-100",
                             "archive_download_url": "https://github.example/artifacts/100.zip",
                             "expired": False},
                        ]}).encode())
                    if url == "https://github.example/artifacts/100.zip":
                        return io.BytesIO(zip_bytes)
                    if url.endswith("/cancel"):
                        cancelled.append(url)
                        return io.BytesIO(b"{}")
                    raise AssertionError(f"unexpected URL: {url}")

                # Epoch time tracks 1000 + clock.now so X-RateLimit-Reset=1120 at t=30 gives 90s.
                with mock.patch.object(bridge.urllib.request, "urlopen", fake_urlopen), \
                        mock.patch.object(bridge.time, "sleep", clock.sleep), \
                        mock.patch.object(bridge.time, "time", lambda: 1000.0 + clock.now):
                    github = bridge.GitHub("o/r", "token")
                    subject = bridge.Bridge(github, TrackingRemote(), out=lambda _: None,
                                            sleep=record_sleep, clock=clock,
                                            poll_seconds=30, start_timeout=300)
                    passed, report = subject.run(SHA, ref_with_base, 75 * 60, max_timeout_seconds=82 * 60)

                self.assertTrue(passed, report)
                self.assertEqual(cancelled, [], "rate-limit 403 must not cancel the running build")
                self.assertGreaterEqual(max(sleeps), expected_min_wait,
                                        f"expected wait >= {expected_min_wait}s, got sleeps={sleeps}")

    def test_http_401_403_404_fail_immediately_before_start_and_are_tolerated_briefly_while_waiting(self):
        # Before any run starts, 401/403/404 fail immediately with zero retries.
        for code in (401, 403, 404):
            with self.subTest(phase="before_start", code=code):
                clock = Clock()
                calls = {"runs": 0}
                ref_with_base = f"{REF}-from-{'c' * 40}"

                def fake_urlopen_pre(request, timeout=120):
                    calls["runs"] += 1
                    raise urllib.error.HTTPError(request.full_url, code, "client error", {}, None)

                with mock.patch.object(bridge.urllib.request, "urlopen", fake_urlopen_pre), \
                        mock.patch.object(bridge.time, "sleep", clock.sleep):
                    github = bridge.GitHub("o/r", "token")
                    subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None,
                                            sleep=clock.sleep, clock=clock,
                                            poll_seconds=30, start_timeout=300)
                    passed, report = subject.run(SHA, ref_with_base, 75 * 60, max_timeout_seconds=82 * 60)

                self.assertFalse(passed)
                self.assertEqual(calls["runs"], 1, f"pre-start HTTP {code} must not be retried")
                self.assertEqual(clock.now, 0.0)
                self.assertTrue(any(f"answered {code}" in line for line in report), report)

        # While waiting on an already-known run, a brief burst of 401 / ordinary 403 / 404
        # recovers without cancelling the run; persistent refusal fails after ~5 minutes.
        for code in (401, 403, 404):
            for persistent in (False, True):
                with self.subTest(phase="waiting", code=code, persistent=persistent):
                    clock = Clock()
                    http_calls = {"run": 0}
                    cancelled = []
                    ref_with_base = f"{REF}-from-{'c' * 40}"
                    pushed = {"yes": False}
                    zip_bytes = artifact_zip()

                    class TrackingRemote(FakeRemote):
                        def push(self, sha, ref):
                            super().push(sha, ref)
                            pushed["yes"] = True

                    def fake_urlopen(request, timeout=120):
                        url = request.full_url
                        if "/workflows/" in url and "/runs" in url:
                            runs = []
                            if pushed["yes"]:
                                runs.append({
                                    "id": 100, "status": "in_progress", "conclusion": None,
                                    "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                                    "run_attempt": 1, "html_url": "https://github.example/runs/100",
                                })
                            return io.BytesIO(json.dumps({"workflow_runs": runs}).encode())
                        if url.endswith("/actions/runs/100"):
                            http_calls["run"] += 1
                            if persistent or http_calls["run"] <= 2:
                                raise urllib.error.HTTPError(url, code, "client error", {}, None)
                            return io.BytesIO(json.dumps({
                                "id": 100, "status": "completed", "conclusion": "success",
                                "head_branch": ref_with_base, "head_sha": SHA, "event": "push",
                                "run_attempt": 1, "html_url": "https://github.example/runs/100",
                            }).encode())
                        if "/actions/runs/100/jobs" in url:
                            return io.BytesIO(json.dumps({"jobs": [
                                {"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress",
                                 "conclusion": None, "runner_id": 10, "steps": []},
                            ]}).encode())
                        if "/actions/runs/100/artifacts" in url:
                            return io.BytesIO(json.dumps({"artifacts": [
                                {"name": f"macos-player-{SHA}-100",
                                 "archive_download_url": "https://github.example/artifacts/100.zip",
                                 "expired": False},
                            ]}).encode())
                        if url == "https://github.example/artifacts/100.zip":
                            return io.BytesIO(zip_bytes)
                        if url.endswith("/cancel"):
                            cancelled.append(url)
                            return io.BytesIO(b"{}")
                        raise AssertionError(f"unexpected URL: {url}")

                    with mock.patch.object(bridge.urllib.request, "urlopen", fake_urlopen), \
                            mock.patch.object(bridge.time, "sleep", clock.sleep):
                        github = bridge.GitHub("o/r", "token")
                        subject = bridge.Bridge(github, TrackingRemote(), out=lambda _: None,
                                                sleep=clock.sleep, clock=clock,
                                                poll_seconds=30, start_timeout=300)
                        passed, report = subject.run(SHA, ref_with_base, 75 * 60, max_timeout_seconds=82 * 60)

                    if not persistent:
                        self.assertTrue(passed, report)
                        self.assertEqual(cancelled, [], f"brief HTTP {code} must not cancel running build")
                        self.assertGreater(http_calls["run"], 2)
                    else:
                        self.assertFalse(passed)
                        self.assertGreaterEqual(clock.now, 5 * 60)
                        self.assertLess(clock.now, 8 * 60)
                        self.assertTrue(any(f"answered {code}" in line for line in report), report)

    def test_non_network_errors_are_not_transient_and_cancel_unseen_or_mismatched_runs(self):
        # Default BridgeError without transient=True and without 5xx/429 is NOT transient.
        self.assertFalse(bridge.is_transient_error(bridge.BridgeError("no workflow run started")))
        self.assertFalse(bridge.is_transient_error(bridge.BridgeError("SHA mismatch")))
        self.assertTrue(bridge.is_transient_error(bridge.BridgeError("GitHub GET run answered 502")))
        self.assertTrue(bridge.is_transient_error(bridge.BridgeError("GitHub GET run answered 429")))
        self.assertTrue(bridge.is_transient_error(bridge.BridgeError("network drop", transient=True)))

        # GitRemote marks only network git failures as transient.
        remote = bridge.GitRemote(".", "https://github.example/o/r.git")
        for stderr, expected in (
            ("fatal: unable to access 'https://github.example/': Could not resolve host: github.example", True),
            ("remote: Permission to o/r.git denied to user.", False),
        ):
            failed = subprocess.CompletedProcess(["git"], 128, "", stderr)
            with mock.patch.object(bridge.subprocess, "run", return_value=failed):
                with self.assertRaises(bridge.BridgeError) as ctx:
                    remote.push(SHA, REF)
            self.assertEqual(bridge.is_transient_error(ctx.exception), expected, stderr)

        # When _wait_for_new_run times out ("no ... run started"), _cancel_unseen MUST still run.
        clock = Clock()
        late_run = {"id": 100, "status": "queued", "conclusion": None, "head_branch": REF,
                    "head_sha": SHA, "event": "push", "html_url": "https://github.example/runs/100"}

        class LateRunGitHub(FakeGitHub):
            def __init__(self):
                super().__init__([("queued", None)], artifact_zip())
                self.timed_out = False

            def runs(self, ref, sha):
                if clock.now >= 300 and self.timed_out:
                    return [late_run]
                if clock.now >= 300:
                    self.timed_out = True
                return []

        github = LateRunGitHub()
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(SHA, REF, 3600)
        self.assertFalse(passed)
        self.assertEqual(github.cancelled, [100], "_cancel_unseen must cancel a late run after start timeout")

        # When run head_sha mismatches expected SHA, the run is NOT treated as a network outage
        # and is cancelled in finally if still unfinished (non-transient BridgeError).
        class WrongShaGitHub(FakeGitHub):
            def run(self, run_id):
                return {**self._run(100, "in_progress", None), "head_sha": "b" * 40}

            def jobs(self, run_id):
                return [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress", "conclusion": None,
                         "runner_id": 10, "steps": []}]

        clock2 = Clock()
        github2 = WrongShaGitHub([("in_progress", None)], artifact_zip())
        subject2 = bridge.Bridge(github2, FakeRemote(), out=lambda _: None, sleep=clock2.sleep, clock=clock2,
                                 poll_seconds=30, start_timeout=300)
        passed2, report2 = subject2.run(SHA, REF, 600)
        self.assertFalse(passed2)
        self.assertEqual(github2.cancelled, [100], "SHA mismatch must cancel the wrong run")
        self.assertTrue(any("expected" in line for line in report2), report2)


class RunAdoptionTests(unittest.TestCase):
    """#1873: adopt already-running or already-green runs for the exact same (ref/base, sha)."""

    BASE = "c" * 40
    OTHER_BASE = "d" * 40
    OTHER_SHA = "b" * 40
    REF_WITH_BASE = f"{REF}-from-{'c' * 40}"

    class AdoptableGitHub(FakeGitHub):
        def __init__(self, initial_runs, *, jobs_by_id=None, artifacts_by_id=None,
                     run_states_by_id=None, fresh_states=(("completed", "success"),),
                     fresh_jobs=None, fresh_artifact=None):
            super().__init__(list(fresh_states), fresh_artifact or artifact_zip(), start_after=1)
            self.initial_runs = list(initial_runs)
            self.jobs_by_id = dict(jobs_by_id or {})
            self.artifacts_by_id = dict(artifacts_by_id or {})
            self.run_states_by_id = {k: list(v) for k, v in (run_states_by_id or {}).items()}
            self.polls_by_id = {}
            self.fresh_jobs = fresh_jobs or settled_jobs("success", build="success", helper="completed", runner=3)
            self.pushed = False

        def mark_pushed(self):
            self.pushed = True

        def runs(self, ref, sha):
            found = list(self.initial_runs)
            if self.pushed:
                status, conclusion = self.states[min(self.polls, len(self.states) - 1)]
                found.append({
                    "id": 200, "status": status, "conclusion": conclusion,
                    "head_branch": ref, "head_sha": sha, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/200",
                })
            return found

        def run(self, run_id):
            if run_id in self.run_states_by_id:
                idx = self.polls_by_id.get(run_id, 0)
                self.polls_by_id[run_id] = idx + 1
                states = self.run_states_by_id[run_id]
                status, conclusion = states[min(idx, len(states) - 1)]
                base = next(r for r in self.initial_runs if r["id"] == run_id)
                return {**base, "status": status, "conclusion": conclusion}
            self.polls += 1
            status, conclusion = self.states[min(self.polls, len(self.states) - 1)]
            return {
                "id": 200, "status": status, "conclusion": conclusion,
                "head_branch": RunAdoptionTests.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                "run_attempt": 1, "html_url": "https://github.example/runs/200",
            }

        def jobs(self, run_id):
            if run_id in self.jobs_by_id:
                return self.jobs_by_id[run_id]
            return self.fresh_jobs

        def artifacts(self, run_id):
            if run_id in self.artifacts_by_id:
                return self.artifacts_by_id[run_id]
            return [{"name": f"macos-player-{SHA}-{run_id}", "archive_download_url": f"zip-{run_id}",
                     "expired": False}]

        def download(self, url):
            return self.artifact

    def _run(self, github, ref=None, sha=SHA, **kwargs):
        ref = ref or self.REF_WITH_BASE
        clock, lines = Clock(), []

        class LinkedRemote(FakeRemote):
            def push(self, push_sha, push_ref):
                super().push(push_sha, push_ref)
                github.mark_pushed()

        remote = LinkedRemote()
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        passed, report = subject.run(sha, ref, 3600, **kwargs)
        return passed, report, lines, remote

    def test_restart_while_run_is_in_progress_adopts_it_without_pushing(self):
        for initial_status in ("in_progress", "queued"):
            with self.subTest(initial_status=initial_status):
                existing = {
                    "id": 150, "status": initial_status, "conclusion": None,
                    "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/150",
                }
                github = self.AdoptableGitHub(
                    [existing],
                    jobs_by_id={150: [{"id": 1, "name": bridge.BUILD_JOB, "status": initial_status,
                                       "conclusion": None, "runner_id": 10 if initial_status == "in_progress" else 0,
                                       "steps": []}]},
                    run_states_by_id={150: [("in_progress", None), ("completed", "success")]},
                )
                passed, report, _, remote = self._run(github)
                self.assertTrue(passed, report)
                self.assertIn("GitHub run: https://github.example/runs/150", report)
                self.assertNotIn("GitHub run: https://github.example/runs/200", report)
                self.assertEqual(remote.events, [], "must not delete or push bridge branch when adopting")
                self.assertEqual(github.cancelled, [])

    def test_adopted_in_progress_run_that_ends_cancelled_with_aggregate_success_is_green(self):
        existing = {
            "id": 155, "status": "in_progress", "conclusion": None,
            "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
            "run_attempt": 1, "html_url": "https://github.example/runs/155",
        }
        completed_jobs = settled_jobs("success", build="success", helper="cancelled", runner=0)
        in_progress_jobs = [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress",
                             "conclusion": None, "runner_id": 10, "steps": []}]

        class TransitioningGitHub(self.AdoptableGitHub):
            def jobs(self, run_id):
                if run_id == 155 and self.polls_by_id.get(155, 0) >= 2:
                    return completed_jobs
                return super().jobs(run_id)

        github = TransitioningGitHub(
            [existing],
            jobs_by_id={155: in_progress_jobs},
            run_states_by_id={155: [("in_progress", None), ("completed", "cancelled")]},
        )
        passed, report, _, remote = self._run(github)
        self.assertTrue(passed, report)
        self.assertIn("GitHub run: https://github.example/runs/155", report)
        self.assertEqual(remote.events, [])
        self.assertEqual(github.cancelled, [])

    def test_adopted_run_cancelled_after_adoption_starts_one_fresh_run_within_budget(self):
        # Prior bridge's guard cancels run 156 while we already adopted it; we must start ONE
        # fresh run (200) inside the existing overall time budget (not reset the budget).
        existing = {
            "id": 156, "status": "in_progress", "conclusion": None,
            "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
            "run_attempt": 1, "html_url": "https://github.example/runs/156",
        }
        in_progress_jobs = [{"id": 9, "name": bridge.BUILD_JOB, "status": "in_progress",
                             "conclusion": None, "runner_id": 5, "steps": []}]
        cancelled_jobs = [{"id": 9, "name": bridge.BUILD_JOB, "status": "completed",
                           "conclusion": "cancelled", "runner_id": 5,
                           "steps": [{"name": "Build", "conclusion": "cancelled"}]}]

        class GuardCancellingGitHub(self.AdoptableGitHub):
            def jobs(self, run_id):
                if run_id == 156:
                    return cancelled_jobs if self.polls_by_id.get(156, 0) >= 1 else in_progress_jobs
                return super().jobs(run_id)

        github = GuardCancellingGitHub(
            [existing],
            run_states_by_id={156: [("completed", "cancelled")]},
            fresh_states=[("in_progress", None), ("completed", "success")],
        )
        passed, report, _, remote = self._run(github)
        self.assertTrue(passed, report)
        self.assertIn("GitHub run: https://github.example/runs/200", report)
        self.assertEqual([e[0] for e in remote.events], ["push", "delete"])

        # Only ONE fresh run is started: if the fresh run is also cancelled, it fails red
        # without pushing a second time.
        github2 = GuardCancellingGitHub(
            [existing],
            run_states_by_id={156: [("completed", "cancelled")]},
            fresh_states=[("completed", "cancelled")],
            fresh_jobs=cancelled_jobs,
        )
        passed2, report2, _, remote2 = self._run(github2)
        self.assertFalse(passed2)
        self.assertEqual([e[0] for e in remote2.events], ["push", "delete"])

        # Budget is NOT reset: adopted run spends 4m before being cancelled inside a 10m budget,
        # so the fresh run times out at the original 10m overall deadline (not 14m).
        clock3 = Clock()

        class BudgetGitHub(self.AdoptableGitHub):
            def run(self, run_id):
                if run_id == 156:
                    if clock3.now >= 4 * 60:
                        return {**existing, "status": "completed", "conclusion": "cancelled"}
                    return {**existing, "status": "in_progress", "conclusion": None}
                return {
                    "id": 200, "status": "in_progress", "conclusion": None,
                    "head_branch": RunAdoptionTests.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/200",
                }

            def jobs(self, run_id):
                if run_id == 156 and clock3.now >= 4 * 60:
                    return cancelled_jobs
                return [{"id": 9, "name": bridge.BUILD_JOB, "status": "in_progress",
                         "conclusion": None, "runner_id": 5,
                         "steps": [{"name": f"step-{int(clock3.now // 60)}", "status": "in_progress",
                                    "conclusion": None}]}]

        github3 = BudgetGitHub([existing], fresh_states=[("in_progress", None)])

        class LinkedRemote3(FakeRemote):
            def push(self, push_sha, push_ref):
                super().push(push_sha, push_ref)
                github3.mark_pushed()

        subject3 = bridge.Bridge(github3, LinkedRemote3(), out=lambda _: None,
                                 sleep=clock3.sleep, clock=clock3, poll_seconds=30, start_timeout=300)
        passed3, report3 = subject3.run(SHA, self.REF_WITH_BASE, 10 * 60, max_timeout_seconds=10 * 60)
        self.assertFalse(passed3)
        self.assertIn("Conclusion: timed out (bridge deadline)", report3)
        self.assertLessEqual(clock3.now, 10 * 60 + 30)

    def test_adopted_run_with_build_or_test_failure_fails_red_without_second_run(self):
        cases = [
            ("build_failure", "failure", [
                {"id": 1, "name": bridge.BUILD_JOB, "status": "completed", "conclusion": "failure",
                 "runner_id": 10, "run_attempt": 1,
                 "steps": [{"name": "Build app", "conclusion": "failure"}]},
            ]),
            ("cancelled_after_test_failure", "cancelled", [
                {"id": 1, "name": bridge.BUILD_JOB, "status": "completed", "conclusion": "failure",
                 "runner_id": 10, "run_attempt": 1,
                 "steps": [{"name": "Run unit tests", "conclusion": "failure"}]},
            ]),
        ]
        for label, conclusion, failed_jobs in cases:
            with self.subTest(label=label):
                existing = {
                    "id": 157, "status": "in_progress", "conclusion": None,
                    "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/157",
                }
                in_progress_jobs = [{"id": 1, "name": bridge.BUILD_JOB, "status": "in_progress",
                                     "conclusion": None, "runner_id": 10, "steps": []}]

                class FailingAdoptedGitHub(self.AdoptableGitHub):
                    def jobs(self, run_id):
                        if run_id == 157 and self.polls_by_id.get(157, 0) >= 1:
                            return failed_jobs
                        return in_progress_jobs

                github = FailingAdoptedGitHub(
                    [existing],
                    run_states_by_id={157: [("completed", conclusion)]},
                )
                passed, report, _, remote = self._run(github)
                self.assertFalse(passed, report)
                self.assertEqual(remote.events, [], "build/test failure in adopted run must not trigger a second run")
                self.assertNotIn("GitHub run: https://github.example/runs/200", report)

    def test_restart_when_run_is_already_green_including_cancelled_with_aggregate_success_adopts_it(self):
        for conclusion in ("success", "cancelled"):
            with self.subTest(conclusion=conclusion):
                existing = {
                    "id": 151, "status": "completed", "conclusion": conclusion,
                    "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/151",
                }
                jobs = settled_jobs("success", build="success",
                                    helper="cancelled" if conclusion == "cancelled" else "completed",
                                    runner=0 if conclusion == "cancelled" else 3)
                github = self.AdoptableGitHub([existing], jobs_by_id={151: jobs})
                passed, report, _, remote = self._run(github)
                self.assertTrue(passed, report)
                self.assertIn("GitHub run: https://github.example/runs/151", report)
                self.assertNotIn("GitHub run: https://github.example/runs/200", report)
                self.assertEqual(remote.events, [], "must not push when adopting an already-green run")
                self.assertEqual(github.cancelled, [])

    def test_restart_when_previous_run_failed_or_manually_cancelled_starts_fresh(self):
        cases = [
            ("failed", "failure", settled_jobs("failure", build="success", helper="completed", runner=3)),
            ("manually_cancelled", "cancelled", [
                {"id": 1, "name": bridge.BUILD_JOB, "status": "completed", "conclusion": "cancelled",
                 "runner_id": 10, "run_attempt": 1, "steps": [{"name": "Build app", "conclusion": "cancelled"}]},
                {"id": 4, "name": bridge.AGGREGATE_JOB, "status": "completed", "conclusion": "skipped",
                 "runner_id": 0, "run_attempt": 1, "steps": []},
            ]),
        ]
        for label, conclusion, jobs in cases:
            with self.subTest(label=label):
                existing = {
                    "id": 152, "status": "completed", "conclusion": conclusion,
                    "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
                    "run_attempt": 1, "html_url": "https://github.example/runs/152",
                }
                github = self.AdoptableGitHub([existing], jobs_by_id={152: jobs})
                passed, report, _, remote = self._run(github)
                self.assertTrue(passed, report)
                self.assertIn("GitHub run: https://github.example/runs/200", report)
                self.assertNotIn("GitHub run: https://github.example/runs/152", report)
                self.assertEqual(remote.events[0], ("push", SHA, self.REF_WITH_BASE))

    def test_restart_when_existing_run_has_different_sha_or_different_base_starts_fresh(self):
        mismatches = [
            ("different_sha_running", {"head_sha": self.OTHER_SHA, "head_branch": self.REF_WITH_BASE,
                                       "status": "in_progress", "conclusion": None}),
            ("different_sha_green", {"head_sha": self.OTHER_SHA, "head_branch": self.REF_WITH_BASE,
                                     "status": "completed", "conclusion": "success"}),
            ("different_base_running", {"head_sha": SHA, "head_branch": f"{REF}-from-{self.OTHER_BASE}",
                                        "status": "in_progress", "conclusion": None}),
            ("different_base_green", {"head_sha": SHA, "head_branch": f"{REF}-from-{self.OTHER_BASE}",
                                      "status": "completed", "conclusion": "success"}),
        ]
        for label, fields in mismatches:
            with self.subTest(label=label):
                existing = {
                    "id": 153, "event": "push", "run_attempt": 1,
                    "html_url": "https://github.example/runs/153", **fields,
                }
                github = self.AdoptableGitHub(
                    [existing],
                    jobs_by_id={153: settled_jobs("success", build="success", helper="completed", runner=3)},
                )
                passed, report, _, remote = self._run(github)
                self.assertTrue(passed, report)
                self.assertIn("GitHub run: https://github.example/runs/200", report)
                self.assertNotIn("GitHub run: https://github.example/runs/153", report)
                self.assertEqual(remote.events[0], ("push", SHA, self.REF_WITH_BASE))

    def test_completed_green_run_with_expired_artifact_is_not_adopted(self):
        existing = {
            "id": 154, "status": "completed", "conclusion": "success",
            "head_branch": self.REF_WITH_BASE, "head_sha": SHA, "event": "push",
            "run_attempt": 1, "html_url": "https://github.example/runs/154",
        }
        github = self.AdoptableGitHub(
            [existing],
            jobs_by_id={154: settled_jobs("success", build="success", helper="completed", runner=3)},
            artifacts_by_id={154: [{"name": f"macos-player-{SHA}-154", "archive_download_url": "old",
                                    "expired": True}]},
        )
        passed, report, _, remote = self._run(github)
        self.assertTrue(passed, report)
        self.assertIn("GitHub run: https://github.example/runs/200", report)
        self.assertEqual(remote.events[0], ("push", SHA, self.REF_WITH_BASE))


class BetaArtifactVerificationTests(unittest.TestCase):
    """#1873: Beta builds verify SHA, build number and channel while keeping checksum and signing checks."""

    BETA_REF = f"mac-ci/main-from-{SHA}"

    def _run_beta(self, artifact, *, run_number=42, conclusion="cancelled", adopt=True):
        if adopt:
            existing = [{
                "id": 160, "status": "completed", "conclusion": conclusion,
                "head_branch": self.BETA_REF, "head_sha": SHA, "event": "push",
                "run_attempt": 1, "run_number": run_number,
                "html_url": "https://github.example/runs/160",
            }]
        else:
            existing = []
        jobs = settled_jobs("success", build="success", helper="cancelled", runner=0)
        github = RunAdoptionTests.AdoptableGitHub(existing, jobs_by_id={160: jobs}, fresh_artifact=artifact)
        clock, lines = Clock(), []

        class LinkedRemote(FakeRemote):
            def push(self, push_sha, push_ref):
                super().push(push_sha, push_ref)
                github.mark_pushed()

        remote = LinkedRemote()
        subject = bridge.Bridge(github, remote, out=lines.append, sleep=clock.sleep, clock=clock,
                                poll_seconds=30, start_timeout=300)
        with tempfile.TemporaryDirectory() as scratch:
            passed, report = subject.run(SHA, self.BETA_REF, 3600, download_dir=scratch)
            extracted = sorted(p.name for p in Path(scratch).iterdir()) if Path(scratch).exists() else []
        return passed, report, remote, extracted

    def test_valid_beta_artifact_passes_and_preserves_signing_and_checksum(self):
        passed, report, remote, extracted = self._run_beta(beta_artifact_zip(build="1925.42"))
        self.assertTrue(passed, report)
        self.assertEqual(remote.events, [])
        self.assertIn("signing.txt", extracted)
        self.assertTrue(any("signing.txt: mode=self-signed" in line for line in report), report)
        self.assertTrue(any("ok-player-macos-arm64.zip SHA-256:" in line for line in report), report)

    def test_beta_rejects_wrong_sha_in_bundle_or_receipt(self):
        for label, kwargs, expected_msg in (
            ("wrong_plist_sha", {"sha": "b" * 40, "source_sha_txt": SHA}, "OKPSourceSHA"),
            ("missing_source_sha_txt", {"sha": SHA, "source_sha_txt": None}, "source-sha.txt is missing"),
            ("wrong_source_sha_txt", {"sha": SHA, "source_sha_txt": "b" * 40}, "source-sha.txt is"),
        ):
            with self.subTest(label=label):
                passed, report, _, _ = self._run_beta(beta_artifact_zip(**kwargs))
                self.assertFalse(passed, report)
                self.assertTrue(any(expected_msg in line for line in report), report)

    def test_beta_rejects_wrong_channel_or_test_build_markers(self):
        for label, kwargs, expected_msg in (
            ("test_build_channel", {"channel": "Test build"}, "OKPReleaseChannel"),
            ("missing_channel", {"channel": None}, "OKPReleaseChannel"),
            ("test_base_marker", {"channel": "Beta", "extra_plist": {"OKPTestBase": "main 1925 (aaaaaaaa)"}},
             "test-build markers"),
        ):
            with self.subTest(label=label):
                passed, report, _, _ = self._run_beta(beta_artifact_zip(**kwargs))
                self.assertFalse(passed, report)
                self.assertTrue(any(expected_msg in line for line in report), report)

    def test_beta_rejects_invalid_or_mismatched_build_number(self):
        for label, kwargs, expected_msg in (
            ("test_build_number", {"build": "1924.1000042"}, "test build number"),
            ("zero_leading_build", {"build": "1925.042"}, "invalid CFBundleVersion"),
            ("malformed_build", {"build": "not-a-build"}, "invalid CFBundleVersion"),
            ("wrong_run_number", {"build": "1925.99"}, "run_number"),
        ):
            with self.subTest(label=label):
                passed, report, _, _ = self._run_beta(beta_artifact_zip(**kwargs), run_number=42)
                self.assertFalse(passed, report)
                self.assertTrue(any(expected_msg in line for line in report), report)

    def test_beta_keeps_checksum_verification(self):
        passed, report, _, _ = self._run_beta(beta_artifact_zip(listed_checksum="0" * 64))
        self.assertFalse(passed, report)
        self.assertTrue(any("does not match" in line for line in report), report)



class RetryAfterWaitAndRerunTests(unittest.TestCase):
    def test_wait_for_new_run_does_not_retry_before_retry_after_when_deadline_shorter(self):
        clock = Clock()
        calls = []

        class RateLimitedRunsGitHub(FakeGitHub):
            def runs(self, ref, sha):
                calls.append(clock())
                raise bridge.BridgeError(
                    "GitHub rate limited (429)",
                    status_code=429,
                    transient=True,
                    retry_after=600,
                )

        github = RateLimitedRunsGitHub([])
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep,
                                clock=clock, poll_seconds=30, start_timeout=120)
        with self.assertRaises(bridge.BridgeError) as ctx:
            subject._wait_for_new_run("mac-ci/test", SHA, set(), deadline=120)
        self.assertTrue(ctx.exception.transient)
        self.assertEqual(calls, [0.0])
        self.assertEqual(clock(), 0.0)

    def test_rerun_failed_honors_retry_after_header(self):
        clock = Clock()
        run_calls = []

        class RateLimitedRerunGitHub(FakeGitHub):
            def rerun_failed(self, run_id):
                pass

            def run(self, run_id):
                run_calls.append(clock())
                if len(run_calls) == 1:
                    raise bridge.BridgeError(
                        "GitHub rate limited (429)",
                        status_code=429,
                        transient=True,
                        retry_after=600,
                    )
                return {"id": run_id, "run_attempt": 2, "status": "in_progress"}

        github = RateLimitedRerunGitHub([])
        subject = bridge.Bridge(github, FakeRemote(), out=lambda _: None, sleep=clock.sleep,
                                clock=clock, poll_seconds=30, start_timeout=120)
        fresh = subject._rerun_failed({"id": 77, "run_attempt": 1}, deadline=1200)
        self.assertIsNotNone(fresh)
        self.assertEqual(fresh["run_attempt"], 2)
        self.assertEqual(run_calls, [10.0, 610.0])


if __name__ == "__main__":
    unittest.main()
