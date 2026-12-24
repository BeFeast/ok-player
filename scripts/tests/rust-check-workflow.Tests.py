#!/usr/bin/env python3
"""One build per commit: what .forgejo/workflows/rust.yml does for each event.

The workflow is parsed and its expressions are evaluated for an event; the shell of a step
runs for real against stand-ins for the scripts that need the network.
"""
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = yaml.load((ROOT / ".forgejo/workflows/rust.yml").read_text(), Loader=yaml.BaseLoader)
JOB = WORKFLOW["jobs"]["rust"]
STEPS = JOB["steps"]

spec = importlib.util.spec_from_file_location("evidence", ROOT / "scripts/ci-head-already-passed.py")
evidence = importlib.util.module_from_spec(spec)
spec.loader.exec_module(evidence)

TOKEN = re.compile(r"\s*('(?:[^']|'')*'|&&|\|\||==|!=|!|[()]|[\w.-]+)")


def evaluate(expression, context):
    """The subset of the Actions expression language that the workflow uses."""
    words, position = [], 0
    expression = expression.strip()
    while position < len(expression):
        match = TOKEN.match(expression, position)
        if not match:
            raise ValueError(f"cannot evaluate {expression!r} at {position}")
        word, position = match[1], match.end()
        if word in ("&&", "||", "!"):
            word = {"&&": " and ", "||": " or ", "!": " not "}[word]
        elif word[0] not in "'()=!":
            word = repr(word == "true") if word in ("true", "false", "success") \
                else repr(context.get(word, ""))
            if match[1] == "success":
                word = "(lambda: True)"
        words.append(word)
    return eval("".join(words), {"__builtins__": {}})  # noqa: S307 - our own workflow


def render(text, context):
    def value(match):
        result = evaluate(match[1], context)
        return str(result).lower() if isinstance(result, bool) else str(result)
    return re.sub(r"\$\{\{(.*?)\}\}", value, text)


def runs_step(step, context):
    condition = step.get("if", "true")
    return bool(evaluate(condition.removeprefix("${{").removesuffix("}}"), context))


def pull(action, head="a" * 40, **more):
    return {"github.event_name": "pull_request", "github.event.action": action,
            "github.ref": "refs/pull/7/head", "github.sha": head,
            "github.event.pull_request.head.sha": head, **more}


def push(sha="c" * 40, **more):
    return {"github.event_name": "push", "github.ref": "refs/heads/main", "github.sha": sha,
            **more}


def step(name):
    found, = [item for item in STEPS if item.get("name") == name]
    return found


class Concurrency(unittest.TestCase):
    def group(self, context):
        return render(WORKFLOW["concurrency"]["group"], context)

    def cancels(self, context):
        return render(WORKFLOW["concurrency"]["cancel-in-progress"], context) == "true"

    def test_edit_neither_cancels_nor_waits_for_the_source_run(self):
        self.assertNotEqual(self.group(pull("edited")), self.group(pull("opened")))

    def test_edits_of_one_head_queue_behind_each_other(self):
        # The earlier edit may be building a head whose source run was cancelled.
        self.assertEqual(self.group(pull("edited")), self.group(pull("edited")))
        self.assertFalse(self.cancels(pull("edited")))

    def test_edit_of_a_new_head_does_not_wait_for_the_old_one(self):
        self.assertNotEqual(self.group(pull("edited")), self.group(pull("edited", "b" * 40)))

    def test_new_push_cancels_the_outdated_source_run(self):
        self.assertEqual(self.group(pull("opened")), self.group(pull("synchronize", "b" * 40)))
        self.assertTrue(self.cancels(pull("synchronize")))

    def test_main_commits_are_independent(self):
        self.assertNotEqual(self.group(push()), self.group(push("d" * 40)))
        self.assertFalse(self.cancels(push()))


class Steps(unittest.TestCase):
    def shell(self, item, context, stubs):
        """Run a step's script in a scratch tree; returns (process, GITHUB_OUTPUT text)."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copy(ROOT / "scripts/check-unfinished-work.py", root / "scripts")
            for name, body in stubs.items():
                (root / "scripts" / name).write_text(body)
                (root / "scripts" / name).chmod(0o755)
            environment = {**os.environ, "RUNNER_TEMP": directory, "PR_NUMBER": "7",
                           "GITHUB_OUTPUT": f"{directory}/output",
                           "HEAD_SHA": render(item.get("env", {}).get("HEAD_SHA", ""), context)}
            result = subprocess.run(["bash", "-e", "-c", render(item["run"], context)], cwd=root,
                                    env=environment, text=True, capture_output=True)
            output = root / "output"
            return result, output.read_text() if output.exists() else ""

    def evidence_arguments(self, context):
        item = step("Reuse source evidence for the same tree")
        stub = '#!/bin/sh\nprintf "%s|" "$@"\n'
        result, output = self.shell(item, context, {"ci-head-already-passed.py": stub})
        self.assertEqual(result.returncode, 0, result.stderr)
        return output.rstrip("|").split("|")

    def test_edit_asks_about_this_job_on_the_head(self):
        self.assertTrue(runs_step(step("Reuse source evidence for the same tree"), pull("edited")))
        self.assertEqual(self.evidence_arguments(pull("edited")),
                         ["--edited", "a" * 40, "rust.yml", JOB["name"]])

    def test_main_asks_about_the_merged_pull_request(self):
        self.assertEqual(self.evidence_arguments(push()),
                         ["--merged", "c" * 40, f"Rust / {JOB['name']} (pull_request)"])

    def test_source_run_never_borrows_a_result(self):
        for action in ("opened", "synchronize", "reopened", "ready_for_review"):
            self.assertFalse(runs_step(step("Reuse source evidence for the same tree"),
                                       pull(action)))

    def test_edit_stops_when_the_evidence_step_does(self):
        item = step("Reuse source evidence for the same tree")
        self.assertNotIn("continue-on-error", item)
        result, _ = self.shell(item, pull("edited"),
                               {"ci-head-already-passed.py": "#!/bin/sh\nexit 1\n"})
        self.assertNotEqual(result.returncode, 0)

    def test_the_evidence_step_names_mark_the_whole_source_check(self):
        names = [item.get("name") for item in STEPS]
        first, passed = names.index(evidence.SOURCE_START), names.index(evidence.SOURCE_PASSED)
        for name in ("Clippy", "Test"):
            self.assertTrue(first < names.index(name) < passed, name)
        reused = pull("edited", **{"steps.source-evidence.outputs.reused": "true"})
        for item in STEPS[first:passed + 1]:
            self.assertTrue(runs_step(item, pull("opened")), item.get("name"))
            self.assertFalse(runs_step(item, reused), item.get("name"))
            self.assertNotIn("continue-on-error", item)

    def last_step(self, title, body="Real text."):
        reader = ("#!/bin/sh\n"
                  f"printf '%s\\n' '{title}' >\"$2/pr-title.txt\"\n"
                  f"printf '%s\\n' '{body}' >\"$2/pr-body.txt\"\n")
        result, _ = self.shell(STEPS[-1], pull("opened"), {"read-forgejo-pr-declaration.py": reader})
        return result.returncode

    def test_last_step_judges_the_text_as_it_is_at_the_end(self):
        for action in ("opened", "synchronize", "edited"):
            self.assertTrue(runs_step(STEPS[-1], pull(action)))
        self.assertTrue(runs_step(
            STEPS[-1], pull("edited", **{"steps.source-evidence.outputs.reused": "true"})))
        self.assertFalse(runs_step(STEPS[-1], push()))
        self.assertEqual(self.last_step("Change the check"), 0)
        self.assertNotEqual(self.last_step("WIP: change the check"), 0)
        self.assertNotEqual(self.last_step("Change", "## Before merge\n\n- [ ] try it"), 0)

    def test_last_step_fails_when_the_text_cannot_be_read(self):
        result, _ = self.shell(STEPS[-1], pull("opened"),
                               {"read-forgejo-pr-declaration.py": "#!/bin/sh\nexit 1\n"})
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
