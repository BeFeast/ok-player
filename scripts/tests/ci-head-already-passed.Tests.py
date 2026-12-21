#!/usr/bin/env python3
"""The edit run reuses source evidence only from a finished success on the head."""
import importlib.util
from pathlib import Path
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

    def test_other_checks_do_not_count(self):
        other = "macOS PR check / Apple Silicon app (GitHub-hosted) (pull_request)"
        self.assertFalse(module.head_passed([st("pending"), st("success", other)], CTX))

    def test_no_statuses_means_build(self):
        self.assertFalse(module.head_passed([], CTX))


if __name__ == "__main__":
    unittest.main()
