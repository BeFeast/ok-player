#!/usr/bin/env python3
"""The two smoke jobs of .forgejo/workflows/rust.yml run every check (#1577).

A whole job is played: conditions are evaluated the way Forgejo's runner does, and the
shell of each step runs for real in a scratch tree where every script, Cargo, curl and
dotnet are stand-ins that note their call and fail on request. Only ci-check.sh is real.
"""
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
WORKFLOW = yaml.load((ROOT / ".forgejo/workflows/rust.yml").read_text(), Loader=yaml.BaseLoader)
DISPLAY, PACKAGING = (WORKFLOW["jobs"][name] for name in ("smokes", "smokes-packaging"))
SCRIPT = re.compile(r"scripts/[\w./-]+\.(?:sh|py)")

# Says what was called; fails when FAIL has a line that is part of the call. A line
# "75 2 NAME" is a machine that is not ready the first two times: exit 75.
STUB = f"""#!{sys.executable}
import os, sys
call = " ".join([os.path.basename(sys.argv[0]), *sys.argv[1:]]).replace(os.environ["HOME"], ".")
with open(os.environ["CALLS"], "a") as calls:
    calls.write(call + "\\n")
if call.startswith("ci-head-already-passed.py"):
    print("reused=" + os.environ["REUSED"])
with open(os.environ["CALLS"]) as calls:
    times = calls.read().splitlines().count(call)
for part in os.environ["FAIL"].splitlines():
    if part.startswith("75 "):
        _, unready, name = part.split(" ", 2)
        if name in call and times <= int(unready):
            sys.exit(75)
    elif part in call:
        sys.exit(1)
"""

PACKAGES = "ci-linux-deps.sh"
PLAYER = "cargo build --manifest-path rust/Cargo.toml -p okp-linux-gtk"
HANDOFF = "cargo test --workspace --test real_mpv_local_handoff"
WEB = "cargo test --workspace --test real_mpv_web"


def condition(step, failed, cancelled, reused):
    """Whether the runner starts the step.

    Without a status function in it, a condition is joined to success(). After a cancel
    Forgejo's runner starts nothing at all; here the condition alone has to say so.
    """
    text = step.get("if", "").strip().removeprefix("${{").removesuffix("}}").strip() or "true"
    if not re.search(r"\b(success|failure|cancelled|always)\(\)", text):
        text = f"success() && ({text})"
    values = {"success()": not failed and not cancelled, "failure()": failed and not cancelled,
              "cancelled()": cancelled, "always()": True, "true": True,
              "github.event_name": "push", "steps.source-evidence.outputs.reused": reused}
    words = re.findall(r"'[^']*'|&&|\|\||==|!=|!|\w+\(\)|[()]|[\w.-]+", text)
    operators = {"&&": "and", "||": "or", "!": "not", "==": "==", "!=": "!=", "(": "(", ")": ")"}
    return eval(" ".join(  # noqa: S307 - our own workflow
        operators.get(word) or (word if word[0] == "'" else repr(values[word])) for word in words))


class Run:
    """One run of the job."""

    def __init__(self, *fail, job=DISPLAY, reused=False, cancel_during=None):
        self.red = False      # what the check on the commit says
        self.red_steps = []
        self.report = ""      # what the last step printed
        cancelled = False
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = root / "calls"
            calls.touch()
            (root / "rust").mkdir()
            for name in {"scripts/ci-linux-deps.sh", *SCRIPT.findall(str(job["steps"]))}:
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
            for step in job["steps"]:
                if not condition(step, self.red, cancelled, str(reused).lower()):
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
        cls.packaging = Run(job=PACKAGING)

    def smokes(self, run):
        return [call for call in run.calls if call.startswith("smoke-linux-")]

    def test_everything_passes(self):
        for run in (self.green, self.packaging):
            self.assertFalse(run.red)
            self.assertEqual(run.listed("FAILED") + run.listed("Not run"), [])
            self.assertIn(f"\n{len(run.calls)} passed, 0 failed, 0 not run", run.report)
        self.assertGreater(len(self.smokes(self.green)), 20)
        self.assertIn(HANDOFF, self.packaging.calls)
        self.assertIn(WEB, self.packaging.calls)

    def test_song_to_film_runs_five_rounds(self):
        self.assertIn(
            "smoke-linux-song-to-film.sh ./rust/target/debug/okp-linux-gtk 5 ./song-to-film",
            self.green.calls,
        )

    def test_a_check_runs_in_one_of_the_two_jobs(self):
        both = set(self.green.calls) & set(self.packaging.calls)
        self.assertEqual({call.split()[0] for call in both}, {PACKAGES, "curl"}, "only the setup is shared")
        for run in (self.green, self.packaging):
            self.assertEqual(len(run.calls), len(set(run.calls)))

    def test_both_jobs_start_together_and_reuse_only_their_own_result(self):
        for job in (DISPLAY, PACKAGING):
            self.assertEqual((job["needs"], job["if"]), (DISPLAY["needs"], DISPLAY["if"]))
            evidence, = [step["run"] for step in job["steps"] if step.get("id") == "source-evidence"]
            self.assertEqual(re.findall(r'"Rust / (.*?) \(pull_request\)"', evidence), [job["name"]])
        self.assertNotEqual(DISPLAY["name"], PACKAGING["name"])

    def test_a_failure_in_the_middle_hides_nothing(self):
        run = Run("smoke-linux-queue-resume.sh")
        self.assertTrue(run.red)
        self.assertEqual(run.calls, self.green.calls)
        self.assertEqual(run.listed("FAILED"), ["./scripts/smoke-linux-queue-resume.sh (exit 1)"])
        self.assertEqual(run.listed("Not run"), [])
        self.assertEqual(len(run.red_steps), 2, "the check and the list")

    def test_two_failures_are_both_listed(self):
        run = Run("smoke-linux-queue-resume.sh", "smoke-linux-ab-loop-session.sh")
        self.assertTrue(run.red)
        self.assertEqual(run.calls, self.green.calls)
        self.assertEqual(run.listed("FAILED"), [
            "./scripts/smoke-linux-queue-resume.sh (exit 1)",
            "./scripts/smoke-linux-ab-loop-session.sh (exit 1)"])

    def test_a_machine_that_was_not_ready_gets_the_check_once_more(self):
        run = Run("75 1 smoke-linux-window-geometry.sh")
        self.assertFalse(run.red)
        self.assertEqual(run.calls.count("smoke-linux-window-geometry.sh"), 2)
        self.assertEqual(set(run.calls), set(self.green.calls))
        self.assertEqual(run.listed("Machine was not ready, run again"),
                         ["./scripts/smoke-linux-window-geometry.sh"])
        self.assertEqual(run.listed("FAILED"), [])
        self.assertEqual(len(run.listed("Passed")), len(self.green.listed("Passed")))
        self.assertIn(f"\n{len(self.green.calls)} passed, 0 failed, 0 not run", run.report)

    def test_a_machine_that_is_never_ready_turns_the_job_red_and_is_blamed(self):
        run = Run("75 9 smoke-linux-window-geometry.sh")
        self.assertTrue(run.red)
        self.assertEqual(run.calls.count("smoke-linux-window-geometry.sh"), 2)
        failed, = run.listed("FAILED")
        self.assertIn("smoke-linux-window-geometry.sh (exit 75 twice: the machine was not ready", failed)

    def test_any_other_failure_is_not_tried_again(self):
        run = Run("smoke-linux-window-geometry.sh")
        self.assertEqual(run.calls.count("smoke-linux-window-geometry.sh"), 1)
        self.assertNotIn("Machine", run.report)

    def test_the_red_steps_alone_keep_the_job_red(self):
        # The list is for people. Losing it must not turn a failure green.
        for job, check in ((DISPLAY, "smoke-linux-toast-behaviour.sh"), (PACKAGING, HANDOFF)):
            without_list = [step for step in job["steps"] if "--report" not in step.get("run", "")]
            self.assertLess(len(without_list), len(job["steps"]))
            self.assertTrue(Run(check, job=dict(job, steps=without_list)).red)

    def test_without_the_player_its_smokes_are_not_run(self):
        run = Run(PLAYER)
        self.assertTrue(run.red)
        self.assertEqual(run.listed("FAILED"), ["player (exit 1)"])
        self.assertEqual(self.smokes(run), [])
        self.assertEqual(len(run.listed("Not run")), len(self.smokes(self.green)))
        self.assertTrue(all(line.endswith("(needs player)") for line in run.listed("Not run")))
        self.assertEqual([call for call in self.green.calls if call not in run.calls],
                         self.smokes(self.green))

    def test_without_the_toolchain_only_the_fast_checks_run(self):
        # The download is one side of a pipe, whose failure plain `bash -e` ignores.
        for job, green, build in ((DISPLAY, self.green, "player"), (PACKAGING, self.packaging, "updater")):
            run = Run("curl", job=job)
            self.assertTrue(run.red)
            self.assertEqual(run.listed("FAILED"), ["toolchain (exit 1)"])
            self.assertEqual(run.calls, green.calls[:green.calls.index(run.calls[-1]) + 1])
            self.assertTrue(run.calls[-1].startswith("curl"))
            self.assertIn(f"{build} (needs toolchain)", run.listed("Not run"))

    def test_without_the_packages_nothing_runs(self):
        for job in (DISPLAY, PACKAGING):
            run = Run(PACKAGES, job=job)
            self.assertTrue(run.red)
            self.assertEqual(run.calls, [PACKAGES])
            self.assertEqual(run.listed("FAILED"), ["packages (exit 1)"])

    def test_a_lost_cache_or_dotnet_action_costs_no_unrelated_check(self):
        run = Run("actions/cache", "actions/setup-dotnet", "dotnet", job=PACKAGING)
        self.assertTrue(run.red)
        self.assertEqual(run.listed("FAILED"), ["velopack (exit 1)"])
        missing, = [call for call in self.packaging.calls if call not in run.calls]
        self.assertIn("real_velopack_pack", missing)
        self.assertFalse(Run("actions/cache").red)
        self.assertFalse(Run("actions/cache", job=PACKAGING).red)

    def test_fast_checks_come_before_the_toolchain(self):
        def slow(call):
            return call.startswith(("curl", "cargo", "dotnet", "signed-updater.Tests.py")) or \
                call.startswith("smoke-linux-") and "appstream" not in call
        calls = self.packaging.calls
        first = next(i for i, call in enumerate(calls) if slow(call))
        self.assertGreater(first, 20)
        self.assertTrue(all(slow(call) for call in calls[first:]))

    def test_reused_evidence_runs_nothing_and_stays_green(self):
        for job in (DISPLAY, PACKAGING):
            run = Run(job=job, reused=True)
            self.assertEqual(run.calls, [])
            # Nothing was recorded, which the list on its own would call an error.
            self.assertFalse(run.red)

    def test_a_cancel_stops_the_job_even_after_a_failure(self):
        run = Run("smoke-linux-file-dialog.sh", cancel_during="smoke-linux-scenes.sh")
        self.assertEqual(run.calls, self.green.calls[:len(run.calls)])
        self.assertTrue(run.calls[-1].startswith("smoke-linux-scenes.sh"))
        self.assertTrue(run.red)


if __name__ == "__main__":
    unittest.main()
