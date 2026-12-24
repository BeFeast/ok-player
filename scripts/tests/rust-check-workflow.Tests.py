#!/usr/bin/env python3
"""What .forgejo/workflows/rust.yml does for each event: one build per commit, and where.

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

TOKEN = re.compile(r"\s*('(?:[^']|'')*'|&&|\|\||==|!=|!|[(),]|[\w.-]+)")


FUNCTIONS = {
    "success": lambda: True,
    # As in Actions: case does not matter, and an unset variable is an empty string.
    "contains": lambda text, part: part.lower() in text.lower(),
    "format": lambda pattern, value: pattern.replace("{0}", value),
}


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
        elif word in ("true", "false"):
            word = str(word == "true")
        elif word[0] not in "'(),=!" and word not in FUNCTIONS:
            word = repr(context.get(word, ""))
        words.append(word)
    return eval("".join(words), {"__builtins__": {}, **FUNCTIONS})  # noqa: S307 - our own workflow


def render(text, context):
    def value(match):
        result = evaluate(match[1], context)
        return str(result).lower() if isinstance(result, bool) else str(result)
    return re.sub(r"\$\{\{(.*?)\}\}", value, text, flags=re.DOTALL)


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
        for name in ("Clippy", "Test", "Clippy and tests in the build queue"):
            self.assertTrue(first < names.index(name) < passed, name)
        reused = pull("edited", **{"steps.source-evidence.outputs.reused": "true"})
        for item in STEPS[first:passed + 1]:
            self.assertTrue(runs_step(item, pull("opened"))
                            or runs_step(item, pull("opened", **{"env.RUST_QUEUE": "true"})),
                            item.get("name"))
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


class Where(unittest.TestCase):
    """Container or build queue: the variables, the author and the steps that follow."""

    ON = {"vars.RUST_QUEUE_RUNNER": "queue-host", "vars.RUST_QUEUE_AUTHORS": "ann bob",
          "vars.RUST_CHECK_RUNNER": "fast-container", "github.repository": "owner/player",
          "github.event.pull_request.head.repo.full_name": "owner/player",
          "github.event.pull_request.user.login": "bob"}

    def place(self, context):
        """(label, whether the job takes the queue path) for an event."""
        queue = render(JOB["env"]["RUST_QUEUE"], context)
        self.assertIn(queue, ("true", "false"))
        return render(JOB["runs-on"], context), queue == "true"

    def test_without_variables_nothing_changes(self):
        off = {**self.ON, "vars.RUST_QUEUE_RUNNER": "", "vars.RUST_QUEUE_AUTHORS": ""}
        self.assertEqual(self.place(pull("opened", **off)), ("fast-container", False))
        self.assertEqual(self.place(pull("opened", **{**off, "vars.RUST_CHECK_RUNNER": ""})),
                         ("ubuntu-latest", False))
        self.assertEqual(self.place(push(**off)), ("fast-container", False))

    def test_listed_author_in_this_repository_uses_the_queue(self):
        self.assertEqual(self.place(pull("opened", **self.ON)), ("queue-host", True))

    def test_everybody_else_stays_in_the_container(self):
        for change in ({"github.event.pull_request.head.repo.full_name": "eve/player"},
                       {"github.event.pull_request.head.repo.full_name": ""},
                       {"github.event.pull_request.user.login": "eve"},
                       {"github.event.pull_request.user.login": "bo"},
                       {"vars.RUST_QUEUE_AUTHORS": ""}):
            self.assertEqual(self.place(pull("opened", **{**self.ON, **change})),
                             ("fast-container", False), change)

    def test_main_stays_in_the_container_that_writes_the_cache(self):
        self.assertEqual(self.place(push(**self.ON)), ("fast-container", False))

    def test_smokes_stay_in_the_container(self):
        self.assertEqual(WORKFLOW["jobs"]["smokes"]["runs-on"], "ubuntu-latest")

    def names(self, queue):
        context = pull("opened", **{"env.RUST_QUEUE": queue})
        return {item["name"] for item in STEPS if "name" in item and runs_step(item, context)}

    def test_each_way_checks_the_source_once(self):
        container, queue = self.names("false"), self.names("true")
        self.assertEqual(queue - container, {"The queue runner has what this job needs",
                                             "Clippy and tests in the build queue"})
        self.assertEqual(container - queue, {
            "Install Rust toolchain", "Install Linux dependencies", "Clippy", "Test",
            "Restore Cargo dependencies and build outputs"})

    def runner_fits(self, queue, client):
        with tempfile.TemporaryDirectory() as home:
            if client:
                path = Path(home, ".local/bin/build-slot")
                path.parent.mkdir(parents=True)
                path.write_text("#!/bin/sh\n")
                path.chmod(0o755)
            return subprocess.run(
                [shutil.which("bash"), "-e", "-c", step("This runner fits the way the job will run")["run"]],
                env={"HOME": home, "PATH": "/nonexistent", "RUST_QUEUE": queue},
                capture_output=True).returncode

    def test_container_steps_never_start_on_the_queue_machine(self):
        self.assertEqual(self.runner_fits("true", client=True), 0)
        self.assertEqual(self.runner_fits("false", client=False), 0)
        self.assertEqual(self.runner_fits("false", client=True), 75)
        self.assertEqual(self.runner_fits("true", client=False), 75)


if __name__ == "__main__":
    unittest.main()
