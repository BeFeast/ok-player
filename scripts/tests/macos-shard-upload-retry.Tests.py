#!/usr/bin/env python3
"""Shard evidence survives a transient artifact-upload failure (#1157).

The action that verifies a part of the app is parsed, not grepped, and its steps, those
of the two actions it uses included, are executed by a small model of the GitHub Actions step runner: `if:` conditions
(`always()`, `steps.<id>.outcome == '...'`, `steps.<id>.outputs.<name> != ''`, `&&`), `continue-on-error`, step
outcomes and the job conclusion. Each upload-artifact step consumes the next
scripted outcome, every other step succeeds, the claim of the part included. The job
fails at its end when the action has reported lost evidence.

What has to hold:
- a transient upload failure is retried under a name of its own, because an upload that
  broke off can keep its name taken, and the job succeeds once one attempt succeeds;
- the verification shard itself runs exactly once whatever the uploads do;
- an upload that keeps failing fails the job instead of passing silently;
- a successful first upload makes no further attempts.
"""
import pathlib
import re
import unittest

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[2]
ACTIONS = ROOT / ".github" / "actions"
WORKFLOW = ROOT / ".github" / "workflows" / "macos-player-preview.yml"
LOST = "OKP_EVIDENCE_LOST=true"
UPLOAD = "actions/upload-artifact@"
SHARD_SCRIPT = "verify-macos-shards.py run-shard"


def verify_steps(action="verify-macos-part"):
    """The steps in the order they run; those of a nested action see its inputs."""
    steps = []
    for step in yaml.safe_load((ACTIONS / action / "action.yml").read_text())["runs"]["steps"]:
        if not str(step.get("uses", "")).startswith("./.github/actions/"):
            steps.append(step)
            continue
        for nested in verify_steps(pathlib.Path(step["uses"]).name):
            text = yaml.safe_dump(nested)
            for name, value in step["with"].items():
                text = text.replace(f"inputs.{name}", strip_expr(str(value)))
            steps.append(yaml.safe_load(text))
    return steps


def jobs_fail_on_lost_evidence():
    """Both jobs that verify end with a step that fails once the action has set the flag."""
    jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]
    return all(any("OKP_EVIDENCE_LOST == 'true'" in str(step.get("if")) and "exit 1" in str(step.get("run"))
                   and "always()" in str(step.get("if")) and not step.get("continue-on-error")
                   for step in jobs[job]["steps"]) for job in ("build", "helpers"))


def strip_expr(cond):
    cond = cond.strip()
    m = re.fullmatch(r"\$\{\{(.*)\}\}", cond, re.S)
    return m.group(1).strip() if m else cond


def evaluate(cond, outcomes, job_failed):
    """Evaluate the subset of GitHub expressions this job uses."""
    if cond is None:
        return not job_failed  # implicit success()
    expr = strip_expr(str(cond))
    terms = [t.strip() for t in expr.split("&&")]
    has_status_fn = False
    result = True
    for term in terms:
        if term == "always()":
            has_status_fn = True
            continue
        if term == "success()":
            has_status_fn = True
            result = result and not job_failed
            continue
        if term == "failure()":
            has_status_fn = True
            result = result and job_failed
            continue
        m = re.fullmatch(r"steps\.([A-Za-z0-9_-]+)\.outcome\s*==\s*'([a-z]+)'", term)
        if m:
            result = result and outcomes.get(m.group(1), "skipped") == m.group(2)
            continue
        if re.fullmatch(r"steps\.own\.outputs\.part\s*!=\s*''", term):
            continue  # the first claim got a part
        if re.fullmatch(r"steps\.settle_\d\.outputs\.claim\s*!=\s*''", term):
            return False
        if re.fullmatch(r"steps\.choose\.outputs\.claim\s*!=\s*''", term):
            continue
        m = re.fullmatch(r"steps\.(\w+)\.outcome\s*!=\s*'skipped'", term)
        if m:
            result = result and outcomes.get(m.group(1), "skipped") != "skipped"
            continue
        raise AssertionError(f"unsupported condition term: {term!r}")
    if not has_status_fn:
        result = result and not job_failed
    return result


def run_job(upload_results):
    """Run the verify steps; upload_results is the outcome of each upload attempt."""
    pending = list(upload_results)
    outcomes, uploads, ran = {}, [], []
    job_failed = False
    for step in verify_steps():
        sid = step.get("id")
        if not evaluate(step.get("if"), outcomes, job_failed):
            if sid:
                outcomes[sid] = "skipped"
            continue
        ran.append(step.get("name"))
        if LOST in str(step.get("run", "")):
            job_failed = jobs_fail_on_lost_evidence()
        if UPLOAD in str(step.get("uses", "")) and not str(sid).startswith("claim"):
            outcome = pending.pop(0) if pending else "success"
            uploads.append((dict(step.get("with") or {}), outcome))
        else:
            outcome = "success"
        if sid:
            outcomes[sid] = outcome
        if outcome == "failure" and not step.get("continue-on-error"):
            job_failed = True
    return {"failed": job_failed, "uploads": uploads, "ran": ran}


def shard_runs(result):
    names = [s.get("name") for s in verify_steps() if SHARD_SCRIPT in str(s.get("run", ""))]
    return sum(1 for n in result["ran"] if n in names)


class ShardUploadRetry(unittest.TestCase):
    def test_a_transient_upload_failure_is_retried_and_the_job_succeeds(self):
        result = run_job(["failure", "success"])
        self.assertFalse(result["failed"])
        self.assertEqual([o for _, o in result["uploads"]], ["failure", "success"])

    def test_two_transient_failures_still_recover(self):
        result = run_job(["failure", "failure", "success"])
        self.assertFalse(result["failed"])
        self.assertEqual(len(result["uploads"]), 3)

    def test_a_permanently_failing_upload_fails_the_job(self):
        result = run_job(["failure"] * 10)
        self.assertTrue(result["failed"])
        self.assertLessEqual(len(result["uploads"]), 3, "retries must be bounded")

    def test_a_successful_upload_is_not_repeated(self):
        result = run_job(["success"])
        self.assertFalse(result["failed"])
        self.assertEqual(len(result["uploads"]), 1)

    def test_every_attempt_keeps_the_content_and_has_a_name_of_its_own(self):
        result = run_job(["failure", "failure", "success"])
        first, _ = result["uploads"][0]
        self.assertIn("steps.own.outputs.passed", first["name"])
        self.assertIn("steps.own.outputs.failed", first["name"])
        self.assertEqual(len({params["name"] for params, _ in result["uploads"]}), 3)
        for params, _ in result["uploads"]:
            self.assertEqual(params["path"], first["path"])
            self.assertEqual(params.get("retention-days"), first.get("retention-days"))
            self.assertNotIn("overwrite", params)

    def test_verification_runs_once_whatever_the_upload_does(self):
        for script in (["success"], ["failure", "success"], ["failure"] * 10):
            with self.subTest(script=script):
                self.assertEqual(shard_runs(run_job(script)), 1)


if __name__ == "__main__":
    unittest.main()
