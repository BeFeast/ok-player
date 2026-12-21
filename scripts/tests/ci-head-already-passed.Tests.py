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

    def test_skipped_run_is_not_evidence(self):
        self.assertFalse(module.head_passed([st("pending"), st("skipped"), st("success")], CTX))

    def test_other_checks_do_not_count(self):
        other = "macOS PR check / Apple Silicon app (GitHub-hosted) (pull_request)"
        self.assertFalse(module.head_passed([st("pending"), st("success", other)], CTX))

    def test_no_statuses_means_build(self):
        self.assertFalse(module.head_passed([], CTX))


class MergedHead(unittest.TestCase):
    """A push to main borrows the evidence of the pull request head it merged."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = directory.name
        self.git("init", "--quiet", "--initial-branch=main")
        self.base = self.commit("source", "one")
        self.git("checkout", "--quiet", "-b", "change")
        self.head = self.commit("source", "two")
        self.git("checkout", "--quiet", "main")

    def git(self, *args):
        identity = ("-c", "user.name=test", "-c", "user.email=test@example.invalid",
                    "-c", "commit.gpgsign=false")
        return subprocess.run(["git", "-C", self.root, *identity, *args], check=True, text=True,
                              stdout=subprocess.PIPE).stdout.strip()

    def commit(self, name, text):
        Path(self.root, name).write_text(text)
        self.git("add", name)
        self.git("commit", "--quiet", "-m", text)
        return self.git("rev-parse", "HEAD")

    def merge(self, *options):
        self.git("merge", "--quiet", "--no-ff", *options, "-m", "merge", "change")
        return self.git("rev-parse", "HEAD")

    def test_merge_with_the_heads_tree_names_the_head(self):
        self.assertEqual(module.merged_head(self.merge(), self.root), self.head)

    def test_merge_of_a_head_behind_main_is_a_new_tree(self):
        self.commit("other", "main moved")
        with self.assertRaises(ValueError):
            module.merged_head(self.merge(), self.root)

    def test_workflow_changed_while_merging_is_a_new_tree(self):
        self.merge()
        Path(self.root, "workflow.yml").write_text("edited in the merge")
        self.git("add", "workflow.yml")
        self.git("commit", "--quiet", "--amend", "--no-edit")
        with self.assertRaises(ValueError):
            module.merged_head(self.git("rev-parse", "HEAD"), self.root)

    def test_plain_commit_has_no_merged_head(self):
        with self.assertRaises(ValueError):
            module.merged_head(self.base, self.root)
        with self.assertRaises(ValueError):
            module.merged_head(self.head, self.root)


if __name__ == "__main__":
    unittest.main()
