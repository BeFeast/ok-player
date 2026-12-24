#!/usr/bin/env python3
"""A run reuses source evidence only from a finished success on the same source."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

SCRIPT = Path(__file__).resolve().parents[1] / "ci-head-already-passed.py"
spec = importlib.util.spec_from_file_location("head_passed", SCRIPT)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
CTX = "Rust / Rust workspace (Linux) (pull_request)"


def st(state, context=CTX):
    return {"status": state, "context": context}


class HeadPassed(unittest.TestCase):
    def test_finished_success_behind_own_pending_is_reused(self):
        self.assertTrue(module.head_passed([st("pending"), st("success"), st("pending")], CTX))

    def test_newest_finished_failure_wins_over_older_success(self):
        self.assertFalse(module.head_passed([st("pending"), st("failure"), st("success")], CTX))

    def test_cancelled_or_errored_run_is_not_evidence(self):
        self.assertFalse(module.head_passed([st("pending"), st("error"), st("success")], CTX))

    def test_only_pending_means_build(self):
        self.assertFalse(module.head_passed([st("pending"), st("pending")], CTX))

    def test_skipped_job_is_not_evidence(self):
        self.assertFalse(module.head_passed([st("pending"), st("skipped")], CTX))

    def test_result_behind_a_run_that_was_skipped_still_decides(self):
        # A title or body edit skips the smokes on a head whose smokes already finished.
        self.assertTrue(module.head_passed([st("skipped"), st("pending"), st("success")], CTX))
        self.assertFalse(module.head_passed([st("skipped"), st("failure"), st("success")], CTX))

    def test_other_checks_do_not_count(self):
        other = "macOS PR check / Apple Silicon app (GitHub-hosted) (pull_request)"
        self.assertFalse(module.head_passed([st("pending"), st("success", other)], CTX))

    def test_no_statuses_means_build(self):
        self.assertFalse(module.head_passed([], CTX))


SHA = "a" * 40
OWN = 100
JOB = "Rust workspace (Linux)"


def run(number, action, status, start=None, passed=None, event="pull_request"):
    """One run as the API reports it, with the conclusions of the two steps that matter."""
    steps = [{"name": "Read pull request declaration", "status": "success", "conclusion": ""}]
    for name, state in ((module.SOURCE_START, start), (module.SOURCE_PASSED, passed)):
        if state:
            steps.append({"name": name, "status": state, "conclusion": ""})
    return {"id": number, "status": status, "steps": steps, "event": event,
            "event_payload": json.dumps({"action": action})}


class EditedRun(unittest.TestCase):
    """What an edit run does, through main(), against the runs the API lists."""

    def edit(self, *runs, checkout=SHA, fail=None):
        """(exit code or message, stdout) of an edit run; its own run is listed too."""
        listed = [run(OWN, "edited", "running"), *runs]
        by_id = {item["id"]: item for item in listed}

        def answer(request, timeout):
            path = request.full_url.split("/repos/owner/player/")[1]
            if fail and fail in path:
                raise OSError("connection lost")
            if path.startswith("actions/runs?"):
                self.assertIn(f"head_sha={SHA}", path)
                self.assertIn("workflow_id=rust.yml", path)
                # As Forgejo answers: asked for one event, it leaves out the runs of later
                # pushes to the branch, which it files under another.
                asked = "event" in parse_qs(urlsplit(path).query)
                reply = {"workflow_runs": [
                    item for item in listed if not asked
                    or json.loads(item["event_payload"])["action"] != "synchronized"]}
            elif path.startswith("actions/runs/"):
                number = int(path.split("/")[2])
                reply = [{"id": number + 1000, "name": "Linux smokes"},
                         {"id": number, "name": JOB}]
            else:
                item = by_id[int(path.split("/")[2])]
                reply = {"name": JOB, "status": item["status"], "steps": item["steps"]}
            return io.BytesIO(json.dumps(reply).encode())

        output = io.StringIO()
        environment = {"FORGEJO_API_URL": "https://forge.example/api/v1", "FORGEJO_TOKEN": "t",
                       "GITHUB_REPOSITORY": "owner/player"}
        head = subprocess.CompletedProcess([], 0, stdout=checkout + "\n")
        with patch.dict(os.environ, environment), patch.object(module, "urlopen", answer), \
                patch("sys.argv", ["x", "--edited", SHA, "rust.yml", JOB]), \
                patch.object(module.subprocess, "run", return_value=head), \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(io.StringIO()):
            try:
                module.main()
            except SystemExit as stop:
                return stop.code, output.getvalue()
        return 0, output.getvalue()

    def assert_builds(self, *runs):
        self.assertEqual(self.edit(*runs), (0, "reused=false\n"))

    def assert_reuses(self, *runs):
        self.assertEqual(self.edit(*runs), (0, "reused=true\n"))

    def assert_stops(self, words, *runs, **how):
        code, output = self.edit(*runs, **how)
        self.assertRegex(str(code), words)
        self.assertEqual(output, "")

    def test_running_or_queued_build_is_neither_repeated_nor_reported_green(self):
        self.assert_stops("still building", run(1, "opened", "running", "success", "waiting"))
        self.assert_stops("still building", run(1, "synchronized", "waiting"))
        self.assert_stops("still building", run(1, "opened", "blocked"))

    def test_running_rebuild_wins_over_an_older_success(self):
        self.assert_stops("still building", run(2, "reopened", "running", "running"),
                          run(1, "opened", "success", "success", "success"))

    def test_finished_build_is_reused(self):
        self.assert_reuses(run(1, "opened", "success", "success", "success"))

    def test_build_of_a_later_push_to_the_branch_is_reused(self):
        self.assert_reuses(run(1, "synchronized", "success", "success", "success"))

    def test_run_of_another_event_on_the_same_commit_does_not_decide(self):
        self.assert_reuses(run(2, None, "failure", "success", "skipped", event="push"),
                           run(1, "opened", "success", "success", "success"))

    def test_text_that_failed_after_the_build_does_not_cost_another_build(self):
        self.assert_reuses(run(1, "opened", "failure", "success", "success"))

    def test_edit_runs_that_built_nothing_do_not_hide_the_build(self):
        self.assert_reuses(run(3, "edited", "failure"), run(2, "edited", "success", "skipped",
                           "skipped"), run(1, "opened", "success", "success", "success"))

    def test_queued_edit_is_not_a_build(self):
        self.assert_reuses(run(101, "edited", "waiting"),
                           run(1, "opened", "success", "success", "success"))
        self.assert_builds(run(101, "edited", "waiting"), run(1, "opened", "cancelled"))

    def test_build_made_by_an_earlier_edit_is_reused(self):
        self.assert_reuses(run(2, "edited", "success", "success", "success"),
                           run(1, "opened", "cancelled", "success", "cancelled"))

    def test_no_build_or_a_cancelled_one_starts_one(self):
        self.assert_builds()
        self.assert_builds(run(1, "opened", "cancelled"))
        self.assert_builds(run(1, "opened", "cancelled", "success", "cancelled"))

    def test_build_stopped_by_its_text_starts_one(self):
        self.assert_builds(run(1, "opened", "failure", "skipped", "skipped"))

    def test_newest_failed_build_wins_over_an_older_success(self):
        self.assert_builds(run(2, "reopened", "failure", "success", "skipped"),
                           run(1, "opened", "success", "success", "success"))

    def test_api_problem_neither_builds_nor_passes(self):
        done = run(1, "opened", "success", "success", "success")
        for path in ("actions/runs?", "actions/runs/1", "actions/jobs/1"):
            self.assert_stops("connection lost", done, fail=path)

    def test_edit_that_checked_out_another_commit_does_not_build_it(self):
        self.assert_stops("belongs to", checkout="b" * 40)


class MergedHead(unittest.TestCase):
    """A push to main borrows the evidence of the pull request it merged."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.origin, self.clone = f"{directory.name}/origin", f"{directory.name}/clone"
        self.git(".", "init", "--quiet", "--initial-branch=main", self.origin)
        self.commit("source", "one")
        self.git(self.origin, "checkout", "--quiet", "-b", "change")
        self.commit("source", "two")
        self.pull_head = self.commit("more", "three")
        self.git(self.origin, "checkout", "--quiet", "main")
        # As after a merge that deletes the branch: only Forgejo's pull request ref is left.
        self.git(self.origin, "update-ref", "refs/pull/7/head", self.pull_head)

    def git(self, root, *args):
        identity = ("-c", "user.name=test", "-c", "user.email=test@example.invalid",
                    "-c", "commit.gpgsign=false")
        return subprocess.run(["git", "-C", root, *identity, *args], check=True, text=True,
                              stdout=subprocess.PIPE).stdout.strip()

    def commit(self, name, text):
        Path(self.origin, name).write_text(text)
        self.git(self.origin, "add", name)
        self.git(self.origin, "commit", "--quiet", "-m", text)
        return self.git(self.origin, "rev-parse", "HEAD")

    def merged_head(self, **pull):
        """What a run for the newest commit of main decides in its own clone."""
        self.git(self.origin, "branch", "--quiet", "-D", "change")
        self.git(".", "clone", "--quiet", self.origin, self.clone)
        sha = self.git(self.clone, "rev-parse", "HEAD")
        answer = {"number": 7, "merged": True, "merge_commit_sha": sha,
                  "head": {"sha": self.pull_head}, **pull}
        return module.merged_head(sha, {f"commits/{sha}/pull": answer}.__getitem__, self.clone)

    def merge(self):
        self.git(self.origin, "merge", "--quiet", "--no-ff", "-m", "merge", "change")

    def squash(self):
        self.git(self.origin, "merge", "--quiet", "--squash", "change")
        self.git(self.origin, "commit", "--quiet", "-m", "squash")

    def test_merge_with_the_heads_tree_names_the_head(self):
        self.merge()
        self.assertEqual(self.merged_head(), self.pull_head)

    def test_squash_with_the_heads_tree_names_the_head(self):
        self.squash()
        self.assertEqual(self.merged_head(), self.pull_head)

    def test_outdated_branch_is_no_evidence(self):
        self.commit("other", "main moved")
        self.merge()
        with self.assertRaisesRegex(ValueError, "is not tree"):
            self.merged_head()

    def test_workflow_edited_while_merging_is_no_evidence(self):
        self.squash()
        self.commit("workflow.yml", "edited")
        with self.assertRaisesRegex(ValueError, "is not tree"):
            self.merged_head()

    def test_commit_that_merged_no_pull_request_is_no_evidence(self):
        self.merge()
        with self.assertRaisesRegex(ValueError, "not the merge commit"):
            self.merged_head(merge_commit_sha="e" * 40)


if __name__ == "__main__":
    unittest.main()
