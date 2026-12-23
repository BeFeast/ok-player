#!/usr/bin/env python3
"""A run reuses source evidence only from a finished success on the same source."""
import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest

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
