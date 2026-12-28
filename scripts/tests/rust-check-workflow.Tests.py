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

TOKEN = re.compile(r"\s*('(?:[^']|'')*'|&&|\|\||==|!=|!|[()]|[\w.-]+)")
FUNCTIONS = {"success": lambda: True}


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
        elif word.isdigit():
            pass
        elif word[0] not in "'()=!" and word not in FUNCTIONS:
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


# A job that may use the queue, and whose queue answered.
QUEUE = {"env.RUST_QUEUE": "true", "steps.queue.outputs.ready": "true",
         "steps.queue-answer.outputs.done": "true"}
NO_MACHINE = {**QUEUE, "steps.queue-answer.outputs.done": ""}


class Steps(unittest.TestCase):
    def shell(self, item, context, stubs):
        """Run a step's script in a scratch tree; returns (process, GITHUB_OUTPUT text)."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            for name in ("check-unfinished-work.py", "closing_words.py"):
                shutil.copy(ROOT / "scripts" / name, root / "scripts")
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

    def smokes_run_for(self, *changed):
        """Whether the smokes start on a pull request that changes these files."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "changed").write_text("\n".join(changed) + "\n")
            script = "git() { cat changed; }\n" + step(
                "Does the change touch what the smokes cover?")["run"]
            subprocess.run(["bash", "-e", "-c", script], cwd=root, check=True, text=True,
                           capture_output=True, env={**os.environ, "BASE_SHA": "a" * 40,
                                                     "GITHUB_OUTPUT": f"{root}/output"})
            output = root / "output"
            return output.exists() and "smokes=true" in output.read_text()

    def test_a_change_of_anything_the_scenes_draw_starts_the_smokes(self):
        shell = "rust/crates/okp-linux-gtk/src/"
        for path in (*(shell + name for name in (
                "main.rs", "up_next_view.rs", "geometry_diagnostics.rs", "about.rs", "window.rs")),
                "rust/crates/okp-linux-gtk/icons/okp-go-up-symbolic.svg",
                "rust/crates/okp-core/src/interaction_geometry.rs",
                "rust/crates/okp-core/src/settings_geometry.rs",
                "scripts/scenes/linux.toml", "scripts/scenes/baselines/linux/osc-floor.png"):
            with self.subTest(path):
                self.assertTrue(self.smokes_run_for("README.md", path))
        self.assertFalse(self.smokes_run_for(
            "README.md", "macos/Package.swift", "rust/crates/okp-core/src/playlist.rs",
            "rust/crates/okp-ffi/src/lib.rs", "docs/scripts/x.md"))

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
                            or runs_step(item, pull("opened", **QUEUE))
                            or runs_step(item, pull("opened", **NO_MACHINE)), item.get("name"))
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

    def test_signed_commit_stops_every_pull_request_run_before_the_build(self):
        item = step("No commit signed by an AI tool")
        for action in ("opened", "synchronize", "reopened", "edited", "ready_for_review"):
            self.assertTrue(runs_step(item, pull(action)))
        self.assertFalse(runs_step(item, push()), "main keeps its history")
        self.assertNotIn("continue-on-error", item)
        self.assertLess(STEPS.index(item), STEPS.index(step(evidence.SOURCE_START)))
        for line, code in (("Co-authored-by: Claude <noreply@anthropic.com>", 1),
                           ("Co-authored-by: Ada Lovelace <ada@example.org>", 0)):
            with tempfile.TemporaryDirectory() as directory:
                (Path(directory) / "scripts").mkdir()
                for name in ("check-commit-attribution.py", "closing_words.py"):
                    shutil.copy(ROOT / "scripts" / name, f"{directory}/scripts")
                commit = ("git -c user.name=T -c user.email=t@example.org -c commit.gpgsign=false"
                          " commit -q --allow-empty -m")
                subprocess.run(["bash", "-e", "-c", f"git init -q; {commit} Start;"
                                " git update-ref refs/remotes/origin/main HEAD;"
                                f" {commit} Change -m '{line}'"], cwd=directory, check=True)
                result = subprocess.run(["bash", "-e", "-c", render(item["run"], pull("opened"))],
                                        cwd=directory, text=True, capture_output=True)
                self.assertEqual(result.returncode, code, result.stderr)

    def test_last_step_fails_when_the_text_cannot_be_read(self):
        result, _ = self.shell(STEPS[-1], pull("opened"),
                               {"read-forgejo-pr-declaration.py": "#!/bin/sh\nexit 1\n"})
        self.assertNotEqual(result.returncode, 0)


class Where(unittest.TestCase):
    """The container or the build queue: the event, the secret and the queue's answer."""

    OWN = {"github.repository": "owner/player", "secrets.OKP_QUEUE_KEY": "key",
           "github.event.pull_request.head.repo.full_name": "owner/player"}

    def may_use_the_queue(self, context):
        answer = render(JOB["env"]["RUST_QUEUE"], context)
        self.assertIn(answer, ("true", "false"))
        return answer == "true"

    def test_only_a_pull_request_from_this_repository_with_the_secret_may(self):
        self.assertTrue(self.may_use_the_queue(pull("opened", **self.OWN)))
        self.assertFalse(self.may_use_the_queue(push(**self.OWN)), "main writes the cache")
        for change in ({"secrets.OKP_QUEUE_KEY": ""},
                       {"github.event.pull_request.head.repo.full_name": "eve/player"},
                       {"github.event.pull_request.head.repo.full_name": ""}):
            self.assertFalse(self.may_use_the_queue(pull("opened", **{**self.OWN, **change})),
                             change)

    def test_only_same_repository_pull_requests_use_the_configured_runner(self):
        own = {**self.OWN, "vars.RUST_CHECK_RUNNER": "light"}
        fork = {**own, "github.event.pull_request.head.repo.full_name": "eve/player"}
        for context, light in ((pull("opened", **own), True), (push(**own), False),
                               (pull("opened", **fork), False), (pull("opened", **self.OWN), False)):
            self.assertEqual(render(JOB["runs-on"], context), "light" if light else "ubuntu-latest")
            self.assertEqual(render(JOB["env"]["RUST_LIGHT_RUNNER"], context), str(light).lower())
            self.assertEqual(render(str(JOB["timeout-minutes"]), context), "40" if light else "90")
        self.assertEqual(WORKFLOW["jobs"]["smokes"]["runs-on"], "ubuntu-latest")

    def test_queue_client_deadline_fits_inside_light_runner_timeout(self):
        spec = importlib.util.spec_from_file_location("rust_queue", ROOT / "scripts/ci-rust-queue.py")
        rust_queue = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rust_queue)
        own = {**self.OWN, "vars.RUST_CHECK_RUNNER": "light"}
        light_timeout_s = int(render(str(JOB["timeout-minutes"]), pull("opened", **own))) * 60
        # Leave at least 5 minutes for checkout, gates, client setup, grace and post steps.
        self.assertLessEqual(rust_queue.DEADLINE_SECONDS + rust_queue.GRACE + 5 * 60, light_timeout_s)
        self.assertLessEqual(rust_queue.RUN_MINUTES * 60, rust_queue.DEADLINE_SECONDS)
        self.assertLessEqual(rust_queue.LAST_CHANCE_SECONDS + 14 * 60, rust_queue.DEADLINE_SECONDS)

    def test_one_step_gets_the_secrets(self):
        holders = [item for item in STEPS if "secrets.OKP_QUEUE" in str(item)]
        self.assertEqual([item["name"] for item in holders], ["Build queue client"])
        everything = (ROOT / ".forgejo/workflows/rust.yml").read_text()
        # Its four lines, and the comparison that says whether there is a key at all.
        self.assertEqual(everything.count("secrets.OKP_QUEUE"), 5)

    def names(self, **context):
        return {item["name"] for item in STEPS
                if "name" in item and runs_step(item, pull("opened", **context))}

    def test_each_way_checks_the_source_once(self):
        container, queue = self.names(), self.names(**QUEUE)
        self.assertEqual(queue - container, {
            "Build queue client", "Send Clippy and the tests to the build queue",
            "Install what the repository checks need",
            "Clippy and tests in the build queue"})
        self.assertEqual(container - queue, {
            "Install Linux dependencies", "Clippy", "Test",
            "Restore Cargo dependencies and build outputs"})

    def test_the_queue_works_while_the_job_does_its_short_checks(self):
        names = [item.get("name") for item in STEPS]
        order = ["Build queue client", "Send Clippy and the tests to the build queue",
                 "Install Rust toolchain", "Format", "Lane split policy tests",
                 "Clippy and tests in the build queue", evidence.SOURCE_PASSED]
        places = [names.index(name) for name in order]
        self.assertEqual(places, sorted(places))
        sent, awaited = (step(name)["run"].split() for name in (order[1], order[5]))
        self.assertEqual((sent[1], awaited[1]), ("start", "wait"))
        self.assertEqual((sent[0], sent[2]), (awaited[0], awaited[2]))

    def test_heavy_steps_require_both_queue_and_light_runner_to_be_off(self):
        heavy = {"Install Linux dependencies", "Restore Cargo dependencies and build outputs",
                 "Clippy", "Test"}
        for queue in ("true", "false"):
            for light in ("true", "false"):
                for ready in ("true", ""):
                    names = self.names(**{**NO_MACHINE, "env.RUST_QUEUE": queue,
                                          "env.RUST_LIGHT_RUNNER": light,
                                          "steps.queue.outputs.ready": ready})
                    self.assertEqual(names & heavy, heavy if queue == light == "false" else set())
                    self.assertNotIn("Install Linux dependencies after the build queue had no machine", names)

    def test_light_runner_requires_the_queue_before_starting_work(self):
        context = pull("opened", **{**self.OWN, "vars.RUST_CHECK_RUNNER": "light",
                                    "secrets.OKP_QUEUE_KEY": ""})
        for name in ("RUST_QUEUE", "RUST_LIGHT_RUNNER"):
            context["env." + name] = render(JOB["env"][name], context)
        guard = step("Require the build queue on a light runner")
        self.assertLess(STEPS.index(guard), STEPS.index(step("Build queue client")))
        self.assertTrue(runs_step(guard, context))
        result = subprocess.run(["bash", "-c", guard["run"]], text=True, capture_output=True)
        self.assertEqual(result.returncode, 75)
        self.assertIn("INFRASTRUCTURE, not a test failure", result.stderr)
        for key, value in (("steps.source-evidence.outputs.reused", "true"),
                           ("env.RUST_QUEUE", "true"), ("env.RUST_LIGHT_RUNNER", "false")):
            self.assertFalse(runs_step(guard, {**context, key: value}))


class Client(unittest.TestCase):
    """scripts/ci-rust-queue-client.sh with a stand-in for ssh."""

    SECRETS = {"OKP_QUEUE_KEY": "PRIVATE-KEY", "OKP_QUEUE_KNOWN_HOSTS": "queue.internal ssh-ed25519 A",
               "OKP_QUEUE_HOST": "queue.internal", "OKP_QUEUE_USER": "somebody"}

    def connect(self, ssh, expected=0, **changes):
        """(what the script printed, its outputs, its home)."""
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        home = Path(directory.name)
        tools = home / "tools"
        tools.mkdir()
        if ssh is not None:
            (tools / "ssh").write_text(f'#!/bin/sh\necho "$*" >"{home}/asked"\n{ssh}\n')
            (tools / "ssh").chmod(0o755)
        for name in ("mkdir", "cat", "chmod", "head", "timeout"):
            (tools / name).symlink_to(shutil.which(name))
        files = {name: str(home / name) for name in ("GITHUB_OUTPUT", "GITHUB_ENV", "GITHUB_PATH")}
        Path(files["GITHUB_OUTPUT"]).touch()
        result = subprocess.run(
            [shutil.which("bash"), ROOT / "scripts/ci-rust-queue-client.sh"], text=True,
            capture_output=True, env={"HOME": str(home), "PATH": str(tools), **files,
                                      **self.SECRETS, **changes})
        self.assertEqual(result.returncode, expected, result.stderr)
        if expected:
            self.assertIn("INFRASTRUCTURE, not a test failure", result.stderr)
        printed = result.stdout + result.stderr
        for secret in ("PRIVATE-KEY", "queue.internal", "somebody"):
            self.assertNotIn(secret, printed)
        return printed, Path(files["GITHUB_OUTPUT"]).read_text(), home

    def test_answer_gives_the_job_a_client_and_its_settings(self):
        printed, outputs, home = self.connect("echo '#!/usr/bin/env python3'")
        self.assertEqual(outputs, "ready=true\n", printed)
        client = home / ".local/bin/build-slot"
        self.assertEqual(client.read_text(), "#!/usr/bin/env python3\n")
        self.assertTrue(os.access(client, os.X_OK))
        self.assertIn("okp-queue fetch-client", (home / "asked").read_text())
        self.assertIn(str(client.parent), (home / "GITHUB_PATH").read_text())
        self.assertIn(f"BUILD_SLOT_CONFIG_DIR={home}/.config/build-slot",
                      (home / "GITHUB_ENV").read_text())
        self.assertEqual((home / ".ssh/okp-queue").stat().st_mode & 0o777, 0o600)
        self.assertIn("StrictHostKeyChecking yes", (home / ".ssh/config").read_text())
        for name in ("GITHUB_ENV", "GITHUB_PATH"):
            self.assertNotIn("PRIVATE-KEY", (home / name).read_text())

    def test_unavailable_client_is_infrastructure(self):
        lost = "echo 'ssh: connect to host queue.internal port 22: refused' >&2; exit 255"
        for ssh, changes in ((lost, {}), ("echo refused", {}), ("true", {}), (None, {}),
                             ("echo '#!/bin/sh'", {"OKP_QUEUE_USER": ""}),
                             ("echo '#!/bin/sh'", {"OKP_QUEUE_HOST": ""})):
            _, outputs, _ = self.connect(ssh, expected=75, **changes)
            self.assertEqual(outputs, "", (ssh, changes))


if __name__ == "__main__":
    unittest.main()
