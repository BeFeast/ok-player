#!/usr/bin/env python3
"""The job "Linux smokes" of .forgejo/workflows/rust.yml runs every check (#1577).

The whole job is played: conditions are evaluated the way Forgejo's runner does, and the
shell of each step runs for real in a scratch tree where every script, Cargo, curl and
dotnet are stand-ins that note their call and fail on request. Only ci-check.sh is real.

On a pull request the build queue's machines run the same steps in parts: scripts/ci-smokes.py
is real there, and so is the workflow it reads.
"""
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
JOB = yaml.load((ROOT / ".forgejo/workflows/rust.yml").read_text(),
                Loader=yaml.BaseLoader)["jobs"]["smokes"]
STEPS = JOB["steps"]
SCRIPT = re.compile(r"scripts/[\w./-]+\.(?:sh|py)")

# Says what was called; fails when FAIL has a line that is part of the call.
STUB = f"""#!{sys.executable}
import os, sys
call = " ".join([os.path.basename(sys.argv[0]), *sys.argv[1:]]).replace(os.environ["HOME"], ".")
with open(os.environ["CALLS"], "a") as calls:
    calls.write(call + "\\n")
if "CARGO_TARGET_DIR" in os.environ:
    sys.exit("the smokes would not find the player")
if call.startswith("ci-head-already-passed.py"):
    print("reused=" + os.environ["REUSED"])
sys.exit(any(part in call for part in os.environ["FAIL"].splitlines()))
"""

spec = importlib.util.spec_from_file_location("ci_smokes", ROOT / "scripts/ci-smokes.py")
smokes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smokes)

PACKAGES = "ci-linux-deps.sh"
PLAYER = "cargo build --manifest-path rust/Cargo.toml -p okp-linux-gtk"
HANDOFF = "cargo test --workspace --test real_mpv_local_handoff"


def condition(step, failed, cancelled, reused, queue=""):
    """Whether the runner starts the step.

    Without a status function in it, a condition is joined to success(). After a cancel
    Forgejo's runner starts nothing at all; here the condition alone has to say so.
    """
    text = step.get("if", "").strip().removeprefix("${{").removesuffix("}}").strip() or "true"
    if not re.search(r"\b(success|failure|cancelled|always)\(\)", text):
        text = f"success() && ({text})"
    values = {"success()": not failed and not cancelled, "failure()": failed and not cancelled,
              "cancelled()": cancelled, "always()": True, "true": True,
              "github.event_name": "push", "steps.source-evidence.outputs.reused": reused,
              "env.RUST_QUEUE": "true" if queue else "false",
              "steps.client.outputs.ready": "true" if queue in ("green", "no machine") else "",
              "steps.queue.outputs.done": "true" if queue == "green" else ""}
    words = re.findall(r"'[^']*'|&&|\|\||==|!=|!|\w+\(\)|[()]|[\w.-]+", text)
    operators = {"&&": "and", "||": "or", "!": "not", "==": "==", "!=": "!=", "(": "(", ")": ")"}
    return eval(" ".join(  # noqa: S307 - our own workflow
        operators.get(word) or (word if word[0] == "'" else repr(values[word])) for word in words))


class Run:
    """One run of the job."""

    def __init__(self, *fail, reused=False, cancel_during=None, queue=""):
        self.red = False      # what the check on the commit says
        self.red_steps = []
        self.report = ""      # what the last step printed
        cancelled = False
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = root / "calls"
            calls.touch()
            (root / "rust").mkdir()
            for name in {"scripts/ci-linux-deps.sh", *SCRIPT.findall(str(STEPS))}:
                self.stub(root / name)
            for name in ("cargo", "curl", "dotnet"):
                self.stub(root / "bin" / name)
            real = ROOT / "scripts/ci-check.sh"
            if real.exists():
                shutil.copy(real, root / "scripts")
            environment = {
                "PATH": f"{root}/bin:/usr/bin:/bin", "HOME": directory, "RUNNER_TEMP": directory,
                "GITHUB_OUTPUT": f"{root}/output", "GITHUB_PATH": f"{root}/path",
                "CALLS": str(calls), "FAIL": "\n".join(fail), "REUSED": str(reused).lower()}
            for step in STEPS:
                if not condition(step, self.red, cancelled, str(reused).lower(), queue):
                    continue
                before = len(calls.read_text().splitlines())
                output = ""
                if "uses" in step:
                    passed = not any(part in step["uses"] for part in fail)
                else:
                    result = subprocess.run(
                        ["bash", "-e", "-c", step["run"]], env=environment, text=True,
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                        cwd=root / step.get("working-directory", "."))
                    passed, output = result.returncode == 0, result.stdout
                if cancel_during and any(
                        cancel_during in call for call in calls.read_text().splitlines()[before:]):
                    cancelled, passed = True, False
                if not passed:
                    self.red_steps.append(step.get("name") or step["uses"])
                    self.red |= step.get("continue-on-error") != "true"
                self.report = output
            self.calls = [call for call in calls.read_text().splitlines()
                          if not call.startswith("ci-head-already-passed.py")]

    @staticmethod
    def stub(path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(STUB)
        path.chmod(0o755)

    def listed(self, title):
        """The lines under a title of the list, without their times."""
        _, found, rest = self.report.partition(f"{title}:\n")
        return [re.fullmatch(r" +\d+ s  (.*)", line)[1]
                for line in rest.split("\n\n")[0].splitlines()] if found else []


class LinuxSmokes(unittest.TestCase):
    maxDiff = None

    @classmethod
    def setUpClass(cls):
        cls.green = Run()

    def smokes(self, run):
        return [call for call in run.calls if call.startswith("smoke-linux-")]

    def test_everything_passes(self):
        self.assertFalse(self.green.red)
        self.assertGreater(len(self.smokes(self.green)), 20)
        self.assertIn(HANDOFF, self.green.calls)
        self.assertEqual(self.green.listed("FAILED") + self.green.listed("Not run"), [])
        self.assertIn(f"\n{len(self.green.calls)} passed, 0 failed, 0 not run", self.green.report)

    def test_a_failure_in_the_middle_hides_nothing(self):
        run = Run("smoke-linux-settings-about.sh")
        self.assertTrue(run.red)
        self.assertEqual(run.calls, self.green.calls)
        self.assertEqual(run.listed("FAILED"), ["./scripts/smoke-linux-settings-about.sh (exit 1)"])
        self.assertEqual(run.listed("Not run"), [])
        self.assertEqual(len(run.red_steps), 2, "the check and the list")

    def test_two_failures_are_both_listed(self):
        run = Run("window-geometry-compact-settle.Tests.sh", "smoke-linux-ab-loop-session.sh")
        self.assertTrue(run.red)
        self.assertEqual(run.calls, self.green.calls)
        self.assertEqual(run.listed("FAILED"), [
            "./scripts/tests/window-geometry-compact-settle.Tests.sh (exit 1)",
            "./scripts/smoke-linux-ab-loop-session.sh (exit 1)"])

    def test_the_red_steps_alone_keep_the_job_red(self):
        # The list is for people. Losing it must not turn a failure green.
        without_list = [step for step in STEPS if "--report" not in step.get("run", "")]
        self.assertLess(len(without_list), len(STEPS))
        STEPS[:], saved = without_list, STEPS[:]
        try:
            self.assertTrue(Run("smoke-linux-toast-behaviour.sh").red)
        finally:
            STEPS[:] = saved

    def test_without_the_player_its_smokes_are_not_run(self):
        run = Run(PLAYER)
        self.assertTrue(run.red)
        self.assertEqual(run.listed("FAILED"), ["player (exit 1)"])
        # AppStream reads the packaging files only.
        self.assertEqual(self.smokes(run), ["smoke-linux-appstream.sh"])
        self.assertEqual(len(run.listed("Not run")), len(self.smokes(self.green)) - 1)
        self.assertTrue(all(line.endswith("(needs player)") for line in run.listed("Not run")))
        self.assertEqual([call for call in self.green.calls if call not in run.calls],
                         self.smokes(self.green)[1:])

    def test_without_the_toolchain_only_the_fast_checks_run(self):
        # The download is one side of a pipe, whose failure plain `bash -e` ignores.
        run = Run("curl")
        self.assertTrue(run.red)
        self.assertEqual(run.listed("FAILED"), ["toolchain (exit 1)"])
        self.assertEqual(run.calls, self.green.calls[:self.green.calls.index(run.calls[-1]) + 1])
        self.assertTrue(run.calls[-1].startswith("curl"))
        self.assertIn("player (needs toolchain)", run.listed("Not run"))

    def test_without_the_packages_nothing_runs(self):
        run = Run(PACKAGES)
        self.assertTrue(run.red)
        self.assertEqual(run.calls, [PACKAGES])
        self.assertEqual(run.listed("FAILED"), ["packages (exit 1)"])

    def test_a_lost_cache_or_dotnet_action_costs_no_unrelated_check(self):
        run = Run("actions/cache", "actions/setup-dotnet", "dotnet")
        self.assertTrue(run.red)
        self.assertEqual(run.listed("FAILED"), ["velopack (exit 1)"])
        missing, = [call for call in self.green.calls if call not in run.calls]
        self.assertIn("real_velopack_pack", missing)
        self.assertFalse(Run("actions/cache").red)

    def test_fast_checks_come_before_the_toolchain_and_the_display(self):
        def slow(call):
            return call.startswith(("curl", "cargo", "dotnet", "signed-updater.Tests.py")) or \
                call.startswith("smoke-linux-") and "appstream" not in call
        first = next(i for i, call in enumerate(self.green.calls) if slow(call))
        self.assertTrue(all(slow(call) for call in self.green.calls[first:]))

    def test_reused_evidence_runs_nothing_and_stays_green(self):
        self.assertTrue(self.green.listed("Passed"))
        run = Run(reused=True)
        self.assertEqual(run.calls, [])
        # Nothing was recorded, which the list on its own would call an error.
        self.assertFalse(run.red)

    def test_a_cancel_stops_the_job_even_after_a_failure(self):
        run = Run("osc-contrast-guard.Tests.sh", cancel_during="smoke-linux-recents-shelf.sh")
        self.assertEqual(run.calls, self.green.calls[:len(run.calls)])
        self.assertTrue(run.calls[-1].startswith("smoke-linux-recents-shelf.sh"))
        self.assertTrue(run.red)


    def test_with_the_queue_the_container_only_waits_for_it(self):
        def names(**state):
            return [step["name"] for step in STEPS if "run" in step and condition(step, False, False, "", **state)]
        reuse, client, ask = "Reuse source evidence for the same tree", "Build queue client", "Every check in the build queue"
        self.assertEqual(names(queue="green"), [reuse, client, ask])
        # A queue that does not answer, or has no machine, costs no check.
        checks = [name for name in names() if name != reuse]
        self.assertEqual(names(queue="no answer"), [reuse, client, *checks])
        self.assertEqual(names(queue="no machine"), [reuse, client, ask, *checks])
        self.assertGreater(len(names()), 40)
        for step in STEPS:
            if step.get("name") in (client, ask):
                self.assertNotIn("continue-on-error", step)


class Parts(unittest.TestCase):
    """scripts/ci-smokes.py on machines of the build queue."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name) / "tree"
        (self.root / "rust").mkdir(parents=True)
        for name in {"scripts/ci-linux-deps.sh", *SCRIPT.findall(str(STEPS))}:
            Run.stub(self.root / name)
        for name in ("cargo", "curl", "dotnet"):
            Run.stub(self.root / "bin" / name)
        shutil.copy(ROOT / "scripts/ci-check.sh", self.root / "scripts")
        shutil.copy(ROOT / "scripts/ci-smokes.py", self.root / "scripts")
        self.workflow = self.root / smokes.WORKFLOW
        self.workflow.parent.mkdir(parents=True)
        # Steps put /usr/bin and the like in front of PATH. Here that is the folder of the
        # stand-ins: the real curl would install a real toolchain.
        text, folders = re.subn(r'echo "[^"]*" >> "\$GITHUB_PATH"', f'echo "{self.root}/bin" >> "$GITHUB_PATH"',
                                (ROOT / smokes.WORKFLOW).read_text())
        self.assertGreater(folders, 2)
        self.workflow.write_text(text)
        self.names = [step["name"] for step in STEPS if "ci-check.sh" in step.get("run", "")
                      and "--report" not in step["run"]]

    def run_part(self, part, parts, fail=""):
        """(exit code, {step name: result}, the calls of the stand-ins, everything printed)."""
        calls = self.root / f"calls-{part}"
        calls.write_text("")
        result = subprocess.run(
            [sys.executable, "-B", self.root / "scripts/ci-smokes.py", "run", str(part), str(parts)],
            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            env={"PATH": f"{self.root}/bin:/usr/bin:/bin", "HOME": str(self.root), "CALLS": str(calls),
                 "FAIL": fail, "REUSED": "", "CARGO_TARGET_DIR": "/elsewhere", "PYTHONPATH": os.pathsep.join(sys.path)})
        lines = {name: word for word, _, name in smokes.LINE.findall(result.stdout)}
        return result.returncode, lines, calls.read_text().splitlines(), result.stdout

    def test_the_parts_together_are_the_whole_job(self):
        steps = smokes.checks()
        self.assertEqual([step["name"] for step in steps], self.names)
        for parts in (1, 2, 5, 9):
            planned = smokes.plan(steps, parts)
            self.assertEqual({step["name"] for part in planned for step in part}, set(self.names))
            providers = {step["name"] for step in steps if step["provides"]}
            ran = [step["name"] for part in planned for step in part if step["name"] not in providers]
            self.assertEqual(sorted(ran), sorted(set(self.names) - providers), "each check once")
            for part in planned:
                for place, step in enumerate(part):
                    if step["needs"]:
                        self.assertIn(step["needs"], [other["provides"] for other in part[:place]])

    def test_a_new_step_is_in_a_part_without_an_edit(self):
        text = self.workflow.read_text()
        last = "      - name: What failed, what did not run and how long each check took\n"
        self.workflow.write_text(text.replace(last, "      - name: Brand new\n        run: "
                                              "./scripts/ci-check.sh --needs player ./scripts/smoke-linux-new.sh\n\n" + last))
        planned = smokes.plan(smokes.checks(self.root), 5)
        part, = [part for part in planned if any(step["name"] == "Brand new" for step in part)]
        self.assertIn("Build the player", [step["name"] for step in part])

    def test_every_step_runs_as_the_job_runs_it(self):
        green, calls = Run().calls, []
        for part in (1, 2, 3):
            code, lines, called, output = self.run_part(part, 3)
            self.assertEqual((code, set(lines.values())), (0, {"passed"}), output)
            calls += called
        # Instead of actions/setup-dotnet, which no step of a shell can call.
        dotnet = {call for call in calls if "dotnet-install.sh" in call or "--list-sdks" in call}
        self.assertEqual(len(dotnet), 2)
        self.assertEqual(set(calls) - dotnet, set(green))

    def test_a_result_is_printed_before_the_next_step_starts(self):
        # A failure must be known even when the machine is lost later.
        _, _, _, output = self.run_part(1, 1, "smoke-linux-settings-about.sh")
        printed = [line for line in output.splitlines() if line.startswith(("==> ", "okp-smoke: "))]
        self.assertEqual([line.split("\t")[-1].removeprefix("==> ") for line in printed],
                         [name for name in self.names for _ in range(2)])

    def test_a_failure_is_named_and_hides_nothing(self):
        code, lines, _, output = self.run_part(1, 1, "smoke-linux-settings-about.sh")
        self.assertEqual(code, 1)
        failed = [name for name, word in lines.items() if word == "failed"]
        self.assertEqual(failed, ["Settings opens About whole and on one grid under a virtual display"])
        self.assertEqual(list(lines), self.names, output)

    def test_without_the_player_a_part_is_red_and_says_what_did_not_run(self):
        code, lines, _, _ = self.run_part(1, 1, PLAYER)
        self.assertEqual(code, 1)
        self.assertEqual(lines["Build the player"], "failed")
        self.assertEqual(lines["Volume thumb follows the pointer under a virtual display"], "not run")


if __name__ == "__main__":
    unittest.main()
