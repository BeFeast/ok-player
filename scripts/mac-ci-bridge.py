#!/usr/bin/env python3
"""Run the GitHub-hosted macOS build for a commit that lives on Forgejo.

Forgejo is the canonical repository, but the Mac builds run on GitHub-hosted runners
(.github/workflows/macos-player-preview.yml). This bridge connects the two without a
GitHub pull request:

  scope   decide whether a change touches the macOS build at all
  run     push the commit to a bridge branch on the GitHub mirror (mac-ci/...), wait
          for the macOS workflow its push starts, mirror that run's conclusion as the
          exit code, download its artifact and delete the bridge branch

The Forgejo workflow .forgejo/workflows/macos-pr-check.yml calls both on every pull
request and every push to main, and `run` alone when it is started by hand. A worker
can call `run` by hand for a Forgejo pull request too; with --forgejo-status the result
is posted as a commit status on that commit. `run` starts a second process, `release`,
that cancels the GitHub run when the bridge itself is killed.

Environment:
  MAC_CI_GITHUB_TOKEN  GitHub token able to push branches (including workflow
                       changes) and read and cancel Actions runs on the mirror
  FORGEJO_TOKEN        Forgejo token, only for --forgejo-status

The bridge never reports success unless the build job and the aggregate job of the GitHub
run passed and the run's build artifact holds the app archive with a matching SHA-256. The
aggregate job has checked the result of every unit test and scenario. The conclusion of the whole run is
not asked for: it is red when GitHub had no Mac for a helper, whose work the others did. Of a run that failed it
downloads the whole evidence instead. A failed, cancelled or
timed-out run, or a run that never starts, is a failure. Before it looks for the
artifact, the bridge names why a run failed (see `diagnose`): GitHub gave a job no
hosted runner, the bridge deadline passed, a job that ran failed a build, test or
verification step, or only an artifact upload failed. When the only cause is that GitHub
had no runner, the bridge first has GitHub run the failed jobs again, which keeps the
jobs that passed. A missing token is a failure too: nothing was built.
"""
import argparse
import calendar
import email.utils
import hashlib
import http.client
import importlib.util
import io
import json
import os
import plistlib
import re
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

# What a change has to touch to need a Mac build. The pull_request paths of
# .github/workflows/macos-player-preview.yml list the same patterns.
MACOS_PATHS = (
    "macos/**",
    "LICENSE*",
    "THIRD-PARTY-NOTICES.md",
    "scripts/build-macos-*.sh",
    "scripts/tests/macos-beta-publisher.Tests.py",
    "scripts/tests/signed-updater-macos.Tests.py",
    "scripts/publish-macos-beta.py",
    "scripts/linux-appimage.py",
    "scripts/generate-macos-*.py",
    "scripts/check-macos-*.py",
    "scripts/macos-*.sh",
    "scripts/tests/macos-*.sh",
    "scripts/mac-ci-bridge.py",
    "scripts/verify",
    "scripts/verify-macos*",
    "scripts/verify-jellyfin-*.py",
    "scripts/tests/serve-fake-jellyfin.py",
    ".github/actions/verify-macos-part/**",
    ".github/actions/claim-macos-part/**",
    ".github/actions/store-macos-evidence/**",
    "brand/**",
    "rust/Cargo.toml",
    "rust/Cargo.lock",
    "rust/crates/okp-ffi/**",
    "rust/crates/okp-session/**",
    "rust/crates/okp-mpv/**",
    "rust/crates/okp-core/**",
    "rust/crates/okp-pairing/**",
    "rust/crates/okp-test-fixtures/**",
    "rust/crates/okp-remote-check/**",
    "rust/packaging/linux/ok-player-archive-keyring.asc",
    "tests/OkPlayer.IntegrationTests/fixtures/subtest.srt",
    ".github/workflows/macos-player-preview.yml",
    ".forgejo/workflows/macos-pr-check.yml",
)
# Branches that verify one scenario (scripts/verify-macos).
SINGLE_REF_PREFIX = "mac-ci/verify/"
BETA_MAIN_PREFIX = "mac-ci/main-from-"
BETA_CHANNEL = "Beta"
BETA_BUILD_VERSION = re.compile(r"^[1-9][0-9]*\.(?:0|[1-9][0-9]*)$")
TEST_BUILD = 1_000_000
WORKFLOW_PATH = ".github/workflows/macos-player-preview.yml"
APP_ARCHIVE = "ok-player-macos-arm64.zip"
CHECKSUMS = "SHA256SUMS.txt"
ARTIFACT_PREFIX = "macos-player-"
BUILD_PREFIX = "macos-build-"
UNIT_PREFIX = "macos-unit-tests-"
STATUS_CONTEXT = "macOS PR check / manual bridge"
SHA = re.compile(r"^[0-9a-f]{40}$")
NO_COMMIT = "0" * 40
BRIDGE_REF = re.compile(r"^mac-ci/[A-Za-z0-9._/-]+$")
BUILD_JOB = "Build Apple Silicon app (GitHub-hosted)"
AGGREGATE_JOB = "Aggregate macOS build and verification"
# A job that only waits: helpers are asked for once the build has its Mac.
GATE_JOB = "Wait until the build has its Mac"
# The Macs that share the work with the build Mac, and the steps in which one asks for the app.
HELPER_JOB = "Help verify the app at 2×"
WAIT_STEPS = ("Is the app built already?", "Wait until the build has stored the app")
# Timeout budgets for the GitHub-hosted workflow (.github/workflows/macos-player-preview.yml):
#   The build Mac builds the app (about 15 minutes) and then shares the unit tests (20) and
#   the scenarios (80) with the helpers. Alone it needs all of that, and its job may take
#   135. The Forgejo workflow passes 145 for the dedicated polling runner.
# Queue gaps while waiting for macos-26 runners do not count against the active budget,
# but the hard wall-clock ceiling (82 min) keeps the run inside the 90 minutes a standard
# Forgejo runner allows, with headroom for checkout and artifact collection. The dedicated
# polling runner allows more; the Forgejo workflow passes its ceiling.
# A run with zero job/step state changes for 55 min is cancelled as stalled. Each part of
# the verification is one step, so this has to be longer than the limit of one.
DEFAULT_ACTIVE_TIMEOUT_MINUTES = 75
DEFAULT_MAX_TIMEOUT_MINUTES = 82
DEFAULT_STALL_TIMEOUT_MINUTES = 55
# GitHub gives up on a job that waited 15 minutes for a macos-26 runner. The bridge has
# the failed jobs run again while what they still need fits: the build and the verification
# after it, or less when the build passed. The time is the real limit: on the polling runner it is enough
# to ask for the build for well over an hour. The count only stops a run that GitHub
# refuses at once every time.
MAX_ALLOCATION_RERUNS = 5
# Consecutive transient network/5xx outage budget while waiting on a GitHub run,
# with exponential backoff capped at MAX_BACKOFF_SECONDS. HTTP 401/403/404 fail immediately.
DEFAULT_OUTAGE_TIMEOUT_MINUTES = 60
OUTAGE_TIMEOUT_SECONDS = DEFAULT_OUTAGE_TIMEOUT_MINUTES * 60
BRIEF_REFUSAL_SECONDS = 300
UNREADABLE_SECONDS = BRIEF_REFUSAL_SECONDS
MAX_BACKOFF_SECONDS = 300
FATAL_HTTP_CODES = (401, 403, 404)
_HTTP_STATUS_RE = re.compile(r"\banswered (\d{3})\b")
_GIT_NETWORK_ERRORS = (
    "could not resolve host",
    "unable to access",
    "failed to connect",
    "connection timed out",
    "connection reset",
    "the remote end hung up unexpectedly",
    "early eof",
    "ssl_connect",
    "gnutls",
    "network is unreachable",
    "temporary failure in name resolution",
    "http 500", "http 502", "http 503", "http 504",
    "returned error: 500", "returned error: 502", "returned error: 503", "returned error: 504",
)
SHARD_RERUN_MINUTES = 30
BUILD_RERUN_MINUTES = 65
QUEUED_STATUSES = ("queued", "waiting", "pending", "requested")
# GitHub's own words on a job it could not place on a hosted runner, and the notice
# it adds while macOS arm64 capacity is short.
NOT_ACQUIRED = "not acquired by runner"
CAPACITY = "capacity constraints"
# Annotations of a job cancelled by a person or by a newer run, not by GitHub.
CANCELLED_ON_PURPOSE = ("was canceled by", "was cancelled by", "higher priority waiting request")
FAILED_STEP = ("failure", "cancelled", "timed_out")


class Diagnosis:
    """Why a macOS run did not pass, read from its jobs before the artifact is checked.

    kind is one of:
      runner_allocation  a job never got a hosted runner: no runner, no steps
      bridge_deadline    the run was still going when the bridge gave up (#1154)
      application        a job that ran failed a build, test or verification step
      artifact_upload    the jobs that ran failed only in an artifact upload step
      cancelled          cancelled or failed with nothing more specific to say
    """

    def __init__(self, kind, short, lines, quiet_jobs=()):
        self.kind, self.short, self.lines, self.quiet_jobs = kind, short, lines, set(quiet_jobs)


def _messages(annotations, job):
    return [str(item.get("message", "")) for item in annotations.get(job.get("id"), [])]


def _failed_steps(job):
    return [step for step in job.get("steps") or [] if step.get("conclusion") in FAILED_STEP]


def _is_upload(step):
    return str(step.get("name", "")).startswith("Upload ")


def unallocated(job, annotations):
    """(no hosted runner, GitHub said so, capacity notice) for a finished job."""
    if job.get("conclusion") not in ("cancelled", "failure") or job.get("steps"):
        return False, False, False
    notes = [note.lower() for note in _messages(annotations, job)]
    said = any(NOT_ACQUIRED in note for note in notes)
    capacity = any(CAPACITY in note for note in notes)
    on_purpose = any(marker in note for note in notes for marker in CANCELLED_ON_PURPOSE)
    # Without GitHub's annotation, a cancelled job that never got a runner and ran no
    # step is the same failure, unless someone or a newer run cancelled it.
    inferred = job.get("runner_id") == 0 and not on_purpose
    return said or inferred, said, capacity


def spare_helper(job):
    """A helper whose end explains nothing: the other Macs do its work, or are the cause.

    It never got a Mac, or was cancelled with the run, or waited for an app that the build
    job never stored. A part it had taken is then missing, and the aggregate says so.
    """
    if job.get("name") == GATE_JOB:
        return True
    if not str(job.get("name", "")).startswith(HELPER_JOB):
        return False
    if job.get("conclusion") == "cancelled" or job.get("conclusion") == "failure" and not job.get("steps"):
        return True
    failed = _failed_steps(job)
    return bool(failed) and all(step.get("name") in WAIT_STEPS for step in failed)


def aggregate_job(run, jobs):
    """The finished aggregate job of the run's current attempt, or None."""
    attempt = run.get("run_attempt") or 1
    return next((job for job in jobs if job.get("name") == AGGREGATE_JOB
                 and job.get("status") == "completed" and job.get("conclusion") in ("success", "failure")
                 and (job.get("run_attempt") or 1) == attempt), None)


def verified(run, jobs):
    """Whether the app was built and the aggregate job found every scenario's result in order."""
    aggregate = aggregate_job(run, jobs)
    built = any(job.get("name") == BUILD_JOB and job.get("conclusion") == "success" for job in jobs)
    return bool(aggregate and aggregate["conclusion"] == "success" and built)


def diagnose(jobs, annotations, sha, deadline=False, deadline_reason=None):
    """Classify a failed run from its jobs and their check-run annotations."""
    retry = (f"The check stays failed until {head_label(sha)} completes the build and every "
             "verification shard in one run; rerun the macOS PR check for this commit.")
    if deadline:
        waiting = [job.get("name") for job in jobs
                   if job.get("status") in ("queued", "waiting", "pending") and not job.get("runner_id")]
        lines = ["Cause: bridge deadline (#1154): the GitHub run was still going when the bridge "
                 "stopped waiting, so it was cancelled. This is not a build or test failure."]
        if deadline_reason:
            lines.append(f"Deadline detail: {deadline_reason}.")
        if waiting:
            lines.append("Still waiting for a hosted runner at the deadline: "
                         + ", ".join(f"'{name}'" for name in waiting))
        return Diagnosis("bridge_deadline", "bridge deadline", lines + [retry])

    allocation, uploads, application, aggregate_failed = [], [], [], False
    for job in jobs:
        if spare_helper(job):
            continue
        missing, said, capacity = unallocated(job, annotations)
        if missing:
            allocation.append((job, said, capacity))
            continue
        if job.get("conclusion") not in ("failure", "cancelled", "timed_out"):
            continue
        if job.get("name") == AGGREGATE_JOB:
            aggregate_failed = True
            continue
        failed = _failed_steps(job)
        if failed and all(_is_upload(step) for step in failed):
            uploads.append((job, failed))
        else:
            application.append((job, failed))

    lines = []
    for job, failed in application:
        steps = ", ".join(f"'{step.get('name')}' {step.get('conclusion')}" for step in failed) \
            or f"job {job.get('conclusion')}"
        lines.append(f"Cause: build or test failure in '{job.get('name')}': {steps}.")
    for job, said, capacity in allocation:
        labels = ", ".join(job.get("labels") or []) or "hosted"
        evidence = ("GitHub: the job was not acquired by a hosted runner"
                    if said else "no runner was assigned and no step ran")
        lines.append(f"Cause: hosted runner allocation failure: '{job.get('name')}' never got a "
                     f"{labels} runner ({evidence}). It ran no step and built nothing.")
        if capacity:
            lines.append("GitHub noted a macOS arm64 capacity constraint.")
    for job, failed in uploads:
        lines.append(f"Cause: artifact upload failed after '{job.get('name')}' ran: "
                     + ", ".join(f"'{step.get('name')}'" for step in failed) + ".")
    aggregate = [job["id"] for job in jobs if job.get("name") == AGGREGATE_JOB and "id" in job]

    if application:
        kind, short = "application", "build or test failure"
    elif allocation:
        kind, short = "runner_allocation", "hosted runner not allocated"
        lines.append("Not a build, test or artifact upload failure and not the bridge deadline: "
                     "any missing build artifact follows from the job that never ran.")
    elif uploads:
        kind, short = "artifact_upload", "artifact upload failed"
        lines.append("The build ran; its artifact did not reach GitHub, so later jobs had nothing to verify.")
    elif aggregate_failed:
        kind, short = "application", "verification failure"
        lines.append(f"Cause: '{AGGREGATE_JOB}' failed: the build or verification evidence is incomplete.")
        aggregate = []
    else:
        kind, short = "cancelled", "cancelled"
        lines.append("Cause: the run was cancelled or failed without a failing step.")
    # The aggregate job's log only repeats what a job that never ran or never uploaded
    # caused, so it is printed only when it is the failure itself.
    quiet = aggregate if kind in ("runner_allocation", "artifact_upload") else []
    return Diagnosis(kind, short, lines + [retry], quiet)


def pattern_regex(pattern):
    parts = []
    for token in re.split(r"(\*\*|\*)", pattern):
        if token == "**":
            parts.append(".*")
        elif token == "*":
            parts.append("[^/]*")
        else:
            parts.append(re.escape(token))
    return re.compile("^" + "".join(parts) + "$")


PATH_REGEXES = tuple(pattern_regex(pattern) for pattern in MACOS_PATHS)


def macos_relevant(paths):
    """The changed paths that need a Mac build."""
    return [path for path in paths if any(regex.match(path) for regex in PATH_REGEXES)]


def changed_paths(repo, base, head):
    """Paths changed between the merge base of `base` and `head`, or None when unknown.

    A renamed file counts under both names, and -z keeps git from quoting a name.
    """
    result = subprocess.run(["git", "-C", repo, "diff", "--name-only", "--no-renames", "-z", f"{base}...{head}"],
                            capture_output=True, text=True, errors="replace")
    if result.returncode != 0:
        return None
    return [path for path in result.stdout.split("\0") if path]


def last_built(github, repo, ref, head):
    """The newest commit of `head`'s first-parent history that passed a Mac build through `ref`.

    None when GitHub knows of none. The first-parent history of main is what main was,
    one push after another.
    """
    history = subprocess.run(["git", "-C", repo, "rev-list", "--first-parent", head],
                             capture_output=True, text=True)
    if history.returncode != 0:
        return None
    # The branch is `ref`, or `ref` with the base commit that `with_base` adds.
    branch = re.compile(re.escape(ref) + r"(-from-[0-9a-f]{40})?")
    built = {sha for name, sha in github.passed_runs() if branch.fullmatch(name)}
    # GitHub calls a run red when a helper got no Mac, although every check passed.
    red = {}
    for run in github.red_runs():
        if branch.fullmatch(run.get("head_branch") or ""):
            red.setdefault(run.get("head_sha"), []).append(run)
    return next((sha for sha in history.stdout.split() if sha in built
                 or any(verified(run, github.jobs(run["id"])) for run in red.get(sha, ()))), None)


def scope(args):
    token = os.environ.get("MAC_CI_GITHUB_TOKEN", "")
    if args.built_ref and token:
        # The previous tip may itself have passed without a build, or its build may have
        # failed or been cancelled; its changes would then never reach a Mac.
        try:
            built = last_built(GitHub(args.github_repo, token, args.github_api),
                               args.repo, args.built_ref, args.head)
        except BridgeError as error:
            print(f"Cannot ask GitHub for the last Mac build: {error}")
            built = None
        print(f"Last commit that passed a Mac build: {built or 'not known'}")
        args.base = built or ""
    # A manual run has no base, and a new branch's push event names the zero commit.
    # An empty base must not reach git: `...<head>` diffs against HEAD, which is <head>.
    no_base = args.base in ("", NO_COMMIT)
    paths = None if no_base else changed_paths(args.repo, args.base, args.head)
    if no_base:
        print("No base commit to compare with; building.")
        relevant = True
    elif paths is None:
        print(f"Cannot diff {args.base}...{head_label(args.head)}; building to be safe.")
        relevant = True
    else:
        matched = macos_relevant(paths)
        relevant = bool(matched)
        if matched:
            print("macOS-relevant changes:")
            for path in matched[:20]:
                print(f"  {path}")
            if len(matched) > 20:
                print(f"  ... and {len(matched) - 20} more")
        else:
            print(f"No macOS-relevant change among {len(paths)} changed file(s).")
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as handle:
            handle.write(f"relevant={'true' if relevant else 'false'}\n")
    return 0


def head_label(sha):
    return sha[:12]


class BridgeError(Exception):
    def __init__(self, message, *, transient=False, status_code=None, retry_after=None):
        super().__init__(message)
        self.transient = bool(transient)
        self.status_code = status_code
        self.retry_after = retry_after


def _error_status_code(error):
    code = getattr(error, "status_code", None)
    if code is not None:
        return code
    match = _HTTP_STATUS_RE.search(str(error))
    return int(match.group(1)) if match else None


def is_transient_error(error):
    """True only for actual transient outages: network errors, 5xx, 429, rate-limit 403, network git errors."""
    if getattr(error, "transient", False):
        return True
    code = _error_status_code(error)
    if code is not None and (code >= 500 or code == 429):
        return True
    return False


def is_briefly_tolerable_refusal(error):
    """Ordinary HTTP 401/403/404 tolerated briefly while waiting on an already-known run."""
    if is_transient_error(error):
        return False
    return _error_status_code(error) in FATAL_HTTP_CODES


def _header(headers, name):
    if not headers:
        return None
    target = name.lower()
    if hasattr(headers, "items"):
        for key, value in headers.items():
            if str(key).lower() == target:
                return str(value).strip()
    return None


def _http_error_body(error):
    if getattr(error, "fp", None) is None:
        return ""
    try:
        raw = error.read()
        return raw.decode("utf-8", "replace") if isinstance(raw, (bytes, bytearray)) else str(raw)
    except Exception:
        return ""


def _parse_retry_after(headers):
    retry_after = _header(headers, "Retry-After")
    if retry_after is not None:
        try:
            return max(0.0, float(retry_after))
        except ValueError:
            try:
                dt = email.utils.parsedate_to_datetime(retry_after)
                return max(0.0, dt.timestamp() - time.time())
            except (TypeError, ValueError):
                pass
    if _header(headers, "X-RateLimit-Remaining") == "0":
        reset = _header(headers, "X-RateLimit-Reset")
        if reset is not None:
            try:
                return max(0.0, float(reset) - time.time())
            except ValueError:
                pass
    return None


class GitHub:
    """The few GitHub REST calls the bridge needs."""

    def __init__(self, repo, token, api="https://api.github.com"):
        self.repo, self.token, self.api = repo, token, api.rstrip("/")

    def _open(self, method, url, body=None, accept="application/vnd.github+json"):
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(url, data=data, method=method)
        request.add_header("Accept", accept)
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
        request.add_header("User-Agent", "ok-player-mac-ci-bridge")
        # Unredirected: artifact and log downloads redirect to signed storage URLs that
        # must not receive the token.
        request.add_unredirected_header("Authorization", f"Bearer {self.token}")
        if data is not None:
            request.add_header("Content-Type", "application/json")
        for attempt in range(4):
            try:
                with urllib.request.urlopen(request, timeout=120) as response:
                    return response.read()
            except urllib.error.HTTPError as error:
                try:
                    body_text = _http_error_body(error)
                    retry_after = _parse_retry_after(error.headers)
                    remaining = _header(error.headers, "X-RateLimit-Remaining")
                    code = error.code
                finally:
                    error.close()
                is_rate_limit = code == 429 or (
                    code == 403 and (
                        retry_after is not None
                        or remaining == "0"
                        or "rate limit" in body_text.lower()
                    )
                )
                if is_rate_limit:
                    raise BridgeError(
                        f"GitHub {method} {url} answered {code}",
                        transient=True,
                        status_code=code,
                        retry_after=retry_after,
                    ) from None
                if code in FATAL_HTTP_CODES or code < 500:
                    raise BridgeError(
                        f"GitHub {method} {url} answered {code}",
                        transient=False,
                        status_code=code,
                    ) from None
                if attempt == 3:
                    raise BridgeError(
                        f"GitHub {method} {url} answered {code}",
                        transient=True,
                        status_code=code,
                    ) from None
            except (OSError, http.client.HTTPException) as error:
                # URLError covers a failed connect. A connection that breaks while the
                # answer is read raises the bare socket or HTTP error instead.
                if attempt == 3:
                    raise BridgeError(
                        f"GitHub {method} {url} failed: {error}",
                        transient=True,
                    ) from None
            time.sleep(5 * (attempt + 1))
        raise AssertionError("unreachable")

    def _json(self, method, path, body=None):
        raw = self._open(method, f"{self.api}/repos/{self.repo}/{path}", body)
        return json.loads(raw) if raw else {}

    def passed_runs(self):
        """(branch, commit) of the bridge runs that passed, newest first.

        GitHub's filtered list can lag behind by minutes. Here that only names an older
        build, which compares more changes, never fewer.
        """
        for page in range(1, 4):
            found = self._json("GET", f"actions/workflows/{Path(WORKFLOW_PATH).name}/runs"
                                      f"?event=push&status=success&per_page=100&page={page}")
            runs = found.get("workflow_runs", [])
            yield from ((run.get("head_branch") or "", run.get("head_sha")) for run in runs)
            if len(runs) < 100:
                return

    def red_runs(self):
        """The newest finished bridge runs that GitHub does not call passed."""
        found = self._json("GET", f"actions/workflows/{Path(WORKFLOW_PATH).name}/runs"
                                  "?event=push&status=completed&per_page=100")
        return [run for run in found.get("workflow_runs", [])
                if run.get("conclusion") in ("cancelled", "failure")]

    def runs(self, ref, sha):
        # Filtered here, not by GitHub: its filtered lists come from an index that has
        # missed a new run for more than five minutes. The plain list shows it at once.
        found = self._json("GET", f"actions/workflows/{Path(WORKFLOW_PATH).name}/runs?per_page=100")
        return [run for run in found.get("workflow_runs", [])
                if (run.get("head_branch"), run.get("head_sha"), run.get("event")) == (ref, sha, "push")]

    def run(self, run_id):
        return self._json("GET", f"actions/runs/{run_id}")

    def cancel(self, run_id):
        self._json("POST", f"actions/runs/{run_id}/cancel")

    def rerun_failed(self, run_id):
        self._json("POST", f"actions/runs/{run_id}/rerun-failed-jobs")

    def artifacts(self, run_id):
        # Two for each part and attempt: more than a page once the failed jobs ran again.
        found = []
        for page in range(1, 11):
            artifacts = self._json("GET", f"actions/runs/{run_id}/artifacts?per_page=100&page={page}").get("artifacts", [])
            found += artifacts
            if len(artifacts) < 100:
                break
        return found

    def download(self, url):
        return self._open("GET", url)

    def jobs(self, run_id):
        return self._json("GET", f"actions/runs/{run_id}/jobs?per_page=100").get("jobs", [])

    def annotations(self, job_id):
        # A job of an Actions run is also a check run; GitHub notes runner trouble there.
        return self._json("GET", f"check-runs/{job_id}/annotations?per_page=50")

    def job_log(self, job_id):
        return self._open("GET", f"{self.api}/repos/{self.repo}/actions/jobs/{job_id}/logs").decode(
            "utf-8", "replace")


class GitRemote:
    """The bridge branch on the mirror, pushed from the local clone."""

    def __init__(self, repo, url, token_variable="MAC_CI_GITHUB_TOKEN"):
        self.repo, self.url = repo, url
        # The helper reads the token from the environment when git asks for it, so the
        # token never appears in an argument list or a log line.
        self.auth = []
        if url.startswith("https://"):
            helper = f'!f() {{ echo username=x-access-token; echo "password=${{{token_variable}}}"; }}; f'
            self.auth = ["-c", "credential.helper=", "-c", f"credential.helper={helper}"]

    def _git(self, *args, check=True):
        result = subprocess.run(["git", "-C", self.repo, *self.auth, *args], capture_output=True, text=True)
        if check and result.returncode != 0:
            stderr = result.stderr.strip()
            low = stderr.lower()
            is_net = any(marker in low for marker in _GIT_NETWORK_ERRORS)
            raise BridgeError(f"git {args[0]} failed: {stderr}", transient=is_net)
        return result

    def sha_of(self, ref):
        output = self._git("ls-remote", self.url, f"refs/heads/{ref}").stdout.split()
        return output[0] if output else None

    def push(self, sha, ref):
        self._git("push", "--force", self.url, f"{sha}:refs/heads/{ref}")

    def delete(self, ref):
        self._git("push", self.url, f":refs/heads/{ref}")

    def delete_if_at(self, ref, sha):
        """Delete the branch unless something else has moved it on; True when deleted."""
        result = self._git("push", f"--force-with-lease=refs/heads/{ref}:{sha}", self.url,
                           f":refs/heads/{ref}", check=False)
        return result.returncode == 0


class Forgejo:
    def __init__(self, api, repo, token):
        self.api, self.repo, self.token = api.rstrip("/"), repo, token

    def status(self, sha, state, description, target_url=None):
        body = {"state": state, "context": STATUS_CONTEXT, "description": description[:140]}
        if target_url:
            body["target_url"] = target_url
        request = urllib.request.Request(f"{self.api}/repos/{self.repo}/statuses/{sha}",
                                         data=json.dumps(body).encode(), method="POST")
        request.add_header("Content-Type", "application/json")
        request.add_header("Authorization", f"token {self.token}")
        try:
            with urllib.request.urlopen(request, timeout=60):
                pass
        except (OSError, http.client.HTTPException) as error:
            print(f"warning: could not post the Forgejo status: {error}", file=sys.stderr)


def jobs_progress_fingerprint(jobs):
    """Canonical snapshot of job and step states used to detect forward progress."""
    items = []
    for job in jobs:
        steps = tuple(
            (step.get("name"), step.get("status"), step.get("conclusion"))
            for step in (job.get("steps") or [])
        )
        items.append((
            job.get("id"),
            job.get("name"),
            job.get("status"),
            job.get("conclusion"),
            bool(job.get("runner_id")),
            steps,
        ))
    items.sort(key=lambda item: (item[0] is None, item[0] or 0, item[1] or ""))
    return tuple(items)


def has_active_job(run, jobs):
    """True when at least one job is actively executing rather than waiting in queue."""
    statuses = [job.get("status") for job in jobs
                if job.get("status") is not None and job.get("name") != GATE_JOB]
    if statuses:
        return any(status == "in_progress" for status in statuses)
    return run.get("status") not in QUEUED_STATUSES


def rerun_minutes(jobs):
    """What a rerun of the failed jobs still needs: the shards, or the build before them."""
    built = any(job.get("name") == BUILD_JOB and job.get("conclusion") == "success" for job in jobs)
    return SHARD_RERUN_MINUTES if built else BUILD_RERUN_MINUTES


def _jobs_status_summary(jobs):
    """Compact counts of job states for CI progress logs."""
    counts = {}
    for job in jobs:
        status = job.get("status")
        if not status:
            continue
        counts[status] = counts.get(status, 0) + 1
    if not counts:
        return ""
    order = ("completed", "in_progress", "queued", "waiting", "pending", "requested")
    parts = [f"{counts[s]} {s}" for s in order if s in counts]
    parts += [f"{counts[s]} {s}" for s in sorted(counts) if s not in order]
    return ", ".join(parts)


class Guard:
    """A process that outlives a killed bridge and cancels its GitHub run.

    A Forgejo runner cancels a job by killing the step's whole process group with SIGKILL,
    and runs no later step. The bridge cannot clean up then, and its GitHub run would keep
    a Mac busy for an hour. This process is in a session of its own, so the kill misses it,
    and it holds none of the step's output, so it never keeps the step open. It reads what
    to cancel from a pipe that only the bridge writes to; the pipe closes when the bridge
    ends, whatever ended it. In a job container that is removed on cancel it dies as well.
    """

    def __init__(self, args):
        self.process = subprocess.Popen(
            [sys.executable, str(Path(__file__).resolve()), "release", "--sha", args.sha,
             "--github-repo", args.github_repo, "--github-api", args.github_api],
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True, cwd="/", text=True)

    def tell(self, **facts):
        try:
            self.process.stdin.write(json.dumps(facts) + "\n")
            self.process.stdin.flush()
        except OSError:
            pass  # Without its guard the bridge still works, and still cleans up itself.


GUARD_CLOCK_SKEW_SECONDS = 15


def _created_within_guard_window(run, died_at):
    created = run.get("created_at")
    if not created:
        return True
    try:
        ts = calendar.timegm(time.strptime(created, "%Y-%m-%dT%H:%M:%SZ"))
    except ValueError:
        return True
    return ts <= died_at + GUARD_CLOCK_SKEW_SECONDS


def release(args, lines=sys.stdin, sleep=time.sleep, utcnow=time.time):
    """The guard's side: wait for the bridge to end, then cancel the run it left behind."""
    facts = {}
    for line in lines:
        facts.update(json.loads(line))
    died_at = utcnow()
    if facts.get("done") or "ref" not in facts:
        return 0
    github = GitHub(args.github_repo, os.environ.get("MAC_CI_GITHUB_TOKEN", ""), args.github_api)
    target_id = facts.get("run_id")
    ended = 0
    for _ in range(12):
        try:
            # Pin to this bridge's single run id so a later bridge run for the same SHA is
            # not cancelled while this guard waits for its own run to finish cancelling.
            if target_id is not None:
                runs = [github.run(target_id)]
            else:
                unknown = [run for run in github.runs(facts["ref"], args.sha)
                           if run["id"] not in facts["known"]
                           and _created_within_guard_window(run, died_at)]
                if unknown:
                    target_id = min(unknown, key=lambda run: run["id"])["id"]
                    runs = [run for run in unknown if run["id"] == target_id]
                else:
                    runs = []
            going = [run for run in runs if run.get("status") != "completed"]
            # A rerun that the bridge had just asked for starts a moment after it was asked.
            ended = ended + 1 if runs and not going else 0
            if ended == 2:
                return 0
            for run in going:
                github.cancel(run["id"])
        except BridgeError:
            pass
        sleep(10)
    return 1


def _matches_ref_and_sha(run, ref, sha):
    """Whether a GitHub workflow run belongs to the exact (ref/base, sha) bridge push."""
    if run.get("head_sha") != sha:
        return False
    if run.get("head_branch") != ref:
        return False
    event = run.get("event")
    if event is not None and event != "push":
        return False
    return True


def _select_artifacts(available, run, build_only):
    """Choose the artifacts to download for a run; returns (artifacts, units, published)."""
    # The whole evidence is eight times the size of the build, and the check waits for
    # it for minutes. A run that passed has judged it, so the build is enough: the app
    # every shard verified, its checksum and the window snapshots. It may be older than
    # the last attempt, which keeps a build that passed; the newest one is what ran.
    # Who asked for a single scenario wants its verdict, which is in the evidence.
    build = [a for a in available if a.get("name", "").startswith(BUILD_PREFIX)][-1:] if build_only else []
    # A rerun of failed jobs leaves the earlier attempt's artifact under the same name.
    # Only the time tells them apart: artifact ids do not grow with it. In GitHub run
    # 51423648583 the second attempt's artifact has the lower id.
    published = [a for a in available if a.get("name", "").startswith(ARTIFACT_PREFIX)]
    started = run.get("run_started_at") or ""
    newest = {a["name"]: a for a in published if (a.get("created_at") or started) >= started}
    # With the build go the logs of the unit tests, which other Macs may have run.
    units = [a for a in available if re.match(rf"{UNIT_PREFIX}\d+-passed-", a.get("name", ""))]
    artifacts = build + units if build else list(newest.values())
    return artifacts, units, published


def _is_beta_ref(ref, sha):
    """True when `ref` is the bridge branch for a first-parent main (Beta) build of `sha`."""
    return ref == f"{BETA_MAIN_PREFIX}{sha}"


def _parse_version_txt(text):
    fields = {}
    for token in text.split():
        if "=" in token:
            key, value = token.split("=", 1)
            fields[key] = value
    return fields


def verify_beta_artifact(bundle, names, archive_bytes, *, expected_sha, expected_run_number=None):
    """Verify SHA, build number, and Beta channel for a Beta build artifact."""
    errors = []
    if "source-sha.txt" not in names:
        errors.append("Beta verification failed: source-sha.txt is missing.")
    else:
        recorded_sha = bundle.read(names["source-sha.txt"]).decode("utf-8", "replace").strip()
        if recorded_sha != expected_sha:
            errors.append(f"Beta verification failed: source-sha.txt is {recorded_sha}, expected {expected_sha}.")

    try:
        with zipfile.ZipFile(io.BytesIO(archive_bytes)) as app_zip:
            info = plistlib.loads(app_zip.read("OK Player.app/Contents/Info.plist"))
    except (KeyError, OSError, zipfile.BadZipFile, plistlib.InvalidFileException) as error:
        errors.append(f"Beta verification failed: cannot read OK Player.app/Contents/Info.plist ({error}).")
        return errors

    bundle_sha = info.get("OKPSourceSHA")
    if bundle_sha != expected_sha:
        errors.append(
            f"Beta verification failed: Info.plist OKPSourceSHA is {bundle_sha!r}, expected {expected_sha!r}."
        )

    channel = info.get("OKPReleaseChannel")
    if channel != BETA_CHANNEL:
        errors.append(
            f"Beta verification failed: Info.plist OKPReleaseChannel is {channel!r}, expected {BETA_CHANNEL!r}."
        )
    if "OKPTestBase" in info or "OKPTestRepairs" in info:
        errors.append("Beta verification failed: Info.plist carries test-build markers (OKPTestBase/OKPTestRepairs).")

    build = info.get("CFBundleVersion")
    if not isinstance(build, str) or not BETA_BUILD_VERSION.fullmatch(build):
        errors.append(f"Beta verification failed: invalid CFBundleVersion {build!r}.")
    else:
        run_part = int(build.split(".")[1])
        if run_part >= TEST_BUILD:
            errors.append(f"Beta verification failed: CFBundleVersion {build!r} is a test build number.")
        elif expected_run_number is not None and int(expected_run_number) > 0 and run_part != int(expected_run_number):
            errors.append(
                f"Beta verification failed: CFBundleVersion {build!r} run number {run_part} "
                f"does not match GitHub run_number {expected_run_number}."
            )

    if "version.txt" in names:
        vfields = _parse_version_txt(bundle.read(names["version.txt"]).decode("utf-8", "replace"))
        if "OKPSourceSHA" in vfields and vfields["OKPSourceSHA"] != expected_sha:
            errors.append(
                f"Beta verification failed: version.txt OKPSourceSHA is {vfields['OKPSourceSHA']!r}, "
                f"expected {expected_sha!r}."
            )
        if "CFBundleVersion" in vfields and isinstance(build, str) and vfields["CFBundleVersion"] != build:
            errors.append(
                f"Beta verification failed: version.txt CFBundleVersion is {vfields['CFBundleVersion']!r}, "
                f"Info.plist has {build!r}."
            )
        if "OKPReleaseChannel" in vfields and vfields["OKPReleaseChannel"] != BETA_CHANNEL:
            errors.append(
                f"Beta verification failed: version.txt OKPReleaseChannel is {vfields['OKPReleaseChannel']!r}, "
                f"expected {BETA_CHANNEL!r}."
            )
        if "OKPTestBase" in vfields or "OKPTestRepairs" in vfields:
            errors.append("Beta verification failed: version.txt carries test-build markers.")

    return errors


def _cancelled_without_failure(run, jobs):
    """True when a completed run ended cancelled without any actual build or test failure."""
    if run.get("status") != "completed" or run.get("conclusion") != "cancelled":
        return False
    for job in jobs:
        if spare_helper(job):
            continue
        if job.get("conclusion") in ("failure", "timed_out"):
            return False
        if any(step.get("conclusion") in ("failure", "timed_out") for step in (job.get("steps") or [])):
            return False
    return True


class Bridge:
    def __init__(self, github, remote, out=print, sleep=time.sleep, clock=time.monotonic,
                 poll_seconds=30, start_timeout=300, forgejo=None, tell_guard=lambda **facts: None,
                 outage_timeout_seconds=OUTAGE_TIMEOUT_SECONDS, max_backoff_seconds=MAX_BACKOFF_SECONDS,
                 brief_refusal_seconds=BRIEF_REFUSAL_SECONDS):
        self.github, self.remote, self.out = github, remote, out
        self.sleep, self.clock, self.poll_seconds = sleep, clock, poll_seconds
        self.start_timeout, self.forgejo = start_timeout, forgejo
        self.tell_guard = tell_guard
        self.outage_timeout_seconds = outage_timeout_seconds
        self.max_backoff_seconds = max_backoff_seconds
        self.brief_refusal_seconds = brief_refusal_seconds

    def _backoff_seconds(self, failures):
        base = max(1, self.poll_seconds)
        return min(self.max_backoff_seconds, base * (2 ** max(0, failures - 1)))

    def _find_adoptable_run(self, ref, sha, existing_runs, *, build_only, deadline=None):
        """Find an already-green or already-running GitHub run for exact (ref, sha).

        Returns (run, jobs) or (None, None).
        """
        matching = [run for run in existing_runs if _matches_ref_and_sha(run, ref, sha)]
        matching.sort(key=lambda item: item.get("id") or 0, reverse=True)

        # First check completed runs: decide by Aggregate macOS build and verification
        # (and Build job), because a green run can have workflow conclusion=cancelled
        # when extra helper jobs were cancelled.
        for candidate in matching:
            if candidate.get("status") != "completed":
                continue
            jobs = self._patiently(
                lambda rid=candidate["id"]: self.github.jobs(rid),
                f"jobs of existing run {candidate['id']}",
                deadline=deadline,
                allow_brief_refusal=False,
            )
            if not verified(candidate, jobs):
                continue
            available = sorted(
                (a for a in self._patiently(
                    lambda rid=candidate["id"]: self.github.artifacts(rid),
                    f"artifacts of existing run {candidate['id']}",
                    deadline=deadline,
                    allow_brief_refusal=False,
                ) if not a.get("expired")),
                key=lambda a: a.get("created_at") or "",
            )
            selected, units, _ = _select_artifacts(available, candidate, build_only)
            if any(a not in units for a in selected):
                return candidate, jobs

        # Otherwise adopt the newest still-running/queued run unless its aggregate job
        # already finished with failure.
        for candidate in matching:
            if candidate.get("status") == "completed":
                continue
            jobs = self._poll_jobs(candidate["id"], allow_brief_refusal=False)
            aggregate = aggregate_job(candidate, jobs or [])
            if aggregate and aggregate.get("conclusion") == "failure":
                continue
            return candidate, jobs

        return None, None

    def run(self, sha, ref, timeout_seconds, download_dir=None, *,
            max_timeout_seconds=None, stall_timeout_seconds=None, beta=None):
        """Build `sha` through the bridge branch `ref`; return (passed, report lines)."""
        run_id, known, finished, report = None, None, False, [f"### macOS build of {sha}"]
        transient_failure = False
        is_beta = _is_beta_ref(ref, sha) if beta is None else bool(beta)
        build_only_if_passed = not ref.startswith(SINGLE_REF_PREFIX)
        wall_clock = timeout_seconds if max_timeout_seconds is None else max_timeout_seconds
        wall_deadline = self.clock() + wall_clock
        self._status(sha, "pending", "Waiting for the GitHub-hosted macOS build")
        try:
            existing_runs = self._patiently(
                lambda: self.github.runs(ref, sha), "existing runs",
                deadline=wall_deadline, allow_brief_refusal=False,
            )
            adopted, adopted_jobs = self._find_adoptable_run(
                ref, sha, existing_runs, build_only=build_only_if_passed, deadline=wall_deadline,
            )
            adopted_run = adopted is not None
            fresh_fallback_used = False
            if adopted is not None:
                run = adopted
                run_id = run["id"]
                if run.get("status") != "completed":
                    adopted_jobs = None
                self.tell_guard(ref=ref, known=[], run_id=run_id)
                self.out(f"Adopted existing GitHub run {run_id} ({run.get('status')}): {run['html_url']}")
                report.append(f"GitHub run: {run['html_url']}")
                self._status(sha, "pending", "Adopted existing GitHub-hosted macOS build", run["html_url"])
            else:
                known = {item["id"] for item in existing_runs}
                self.tell_guard(ref=ref, known=sorted(known))
                if self.remote.sha_of(ref) == sha:
                    # A push that changes nothing starts no workflow run.
                    self.remote.delete(ref)
                self.remote.push(sha, ref)
                self.out(f"Pushed {head_label(sha)} to the bridge branch {ref}.")
                run = self._wait_for_new_run(
                    ref, sha, known,
                    deadline=min(self.clock() + self.start_timeout, wall_deadline),
                )
                run_id = run["id"]
                self.tell_guard(run_id=run_id)
                self.out(f"GitHub run: {run['html_url']}")
                report.append(f"GitHub run: {run['html_url']}")
                self._status(sha, "pending", "GitHub-hosted macOS build running", run["html_url"])
                adopted_jobs = None
            reruns = 0
            while True:
                remaining_wall = max(0.0, wall_deadline - self.clock())
                run, deadline_reason, jobs = self._wait_for_completion(
                    run,
                    min(timeout_seconds, remaining_wall) if fresh_fallback_used else timeout_seconds,
                    max_timeout_seconds=remaining_wall,
                    stall_timeout_seconds=stall_timeout_seconds,
                )
                if run.get("head_sha") and run["head_sha"] != sha:
                    raise BridgeError(
                        f"GitHub run {run_id} built {head_label(run['head_sha'])}, "
                        f"expected {head_label(sha)}"
                    )
                completed = run.get("status") == "completed"
                conclusion = run.get("conclusion") if completed else "timed out (bridge deadline)"
                passed = completed and conclusion == "success"
                diagnosis = None
                if not passed:
                    # The jobs explain a missing ZIP, and they are the verdict on a run that is
                    # red for want of a helper: decide by the list that ended the wait, and
                    # never take one that cannot be read for an empty one.
                    if completed:
                        if adopted_jobs is not None:
                            jobs, adopted_jobs = adopted_jobs, None
                        else:
                            jobs = self._patiently(
                                lambda: self.github.jobs(run_id), "the run's jobs",
                                deadline=wall_deadline, allow_brief_refusal=True,
                            )
                    jobs = jobs or []
                    if verified(run, jobs):
                        passed, conclusion = True, "success (every check is done; not every Mac was needed)"
                    else:
                        if not completed and deadline_reason is None:
                            conclusion = "failure"
                        diagnosis = diagnose(jobs, self._annotations(jobs), sha,
                                             deadline=deadline_reason is not None,
                                             deadline_reason=deadline_reason)
                left = wall_deadline - self.clock()
                if (diagnosis and diagnosis.kind == "runner_allocation"
                        and reruns < MAX_ALLOCATION_RERUNS
                        and left >= rerun_minutes(jobs) * 60):
                    again = self._rerun_failed(run)
                    if again:
                        run, reruns, adopted_jobs = again, reruns + 1, None
                        line = f"GitHub had no runner for a job; its failed jobs run again ({reruns})."
                        report.append(line)
                        self.out(line)
                        continue
                if (not passed and adopted_run and not fresh_fallback_used
                        and _cancelled_without_failure(run, jobs) and left > 0):
                    old_run_id = run_id
                    fresh_fallback_used = True
                    adopted_run = False
                    adopted_jobs = None
                    reruns = 0
                    line = f"Adopted GitHub run {old_run_id} was cancelled; starting a fresh build."
                    self.out(line)
                    report.append(line)
                    existing_now = self._patiently(
                        lambda: self.github.runs(ref, sha), "existing runs",
                        deadline=wall_deadline, allow_brief_refusal=False,
                    )
                    known = {item["id"] for item in existing_now} | {old_run_id}
                    run_id = None
                    self.tell_guard(ref=ref, known=sorted(known), run_id=None)
                    if self.remote.sha_of(ref) == sha:
                        self.remote.delete(ref)
                    self.remote.push(sha, ref)
                    self.out(f"Pushed {head_label(sha)} to the bridge branch {ref}.")
                    run = self._wait_for_new_run(
                        ref, sha, known,
                        deadline=min(self.clock() + self.start_timeout, wall_deadline),
                    )
                    run_id = run["id"]
                    self.tell_guard(run_id=run_id)
                    self.out(f"GitHub run: {run['html_url']}")
                    report.append(f"GitHub run: {run['html_url']}")
                    self._status(sha, "pending", "GitHub-hosted macOS build running", run["html_url"])
                    continue
                break
            finished = completed
            report.append(f"Conclusion: {conclusion}")
            self.out(f"GitHub run concluded: {conclusion}")
            if diagnosis:
                for line in diagnosis.lines:
                    self.out(f"::error::{line}" if line.startswith("Cause:") else line)
                report += diagnosis.lines
            if not completed:
                self._cancel(run_id)
                finished = True
            if diagnosis and deadline_reason is None:
                self._print_failure(jobs, diagnosis.quiet_jobs)
            app_ok, lines = self._collect(
                run, download_dir, diagnosis, expected_sha=sha,
                build_only=passed and build_only_if_passed,
                beta=is_beta and passed,
                deadline=wall_deadline,
            )
            report += lines
            if passed and not app_ok:
                report.append("The run passed but its artifact has no verified app archive.")
                passed = False
            description = f"macOS build {conclusion}"
            if diagnosis:
                description += f": {diagnosis.short}"
            self._status(sha, "success" if passed else "failure", description, run["html_url"])
            return passed, report
        except BridgeError as error:
            transient_failure = is_transient_error(error)
            report.append(f"Bridge error: {error}")
            self.out(f"error: {error}")
            self._status(sha, "error", f"macOS bridge error: {error}")
            return False, report
        finally:
            if run_id is not None and not finished and not transient_failure:
                self._cancel(run_id)
            elif run_id is None and known is not None and not transient_failure:
                self._cancel_unseen(ref, sha, known)
            self.tell_guard(done=True)
            try:
                if self.remote.delete_if_at(ref, sha):
                    self.out(f"Deleted the bridge branch {ref}.")
                else:
                    self.out(f"Left the bridge branch {ref}: it is gone or a newer push moved it.")
            except BridgeError as error:
                self.out(f"warning: {error}")

    def _status(self, sha, state, description, target_url=None):
        if self.forgejo:
            self.forgejo.status(sha, state, description, target_url)

    def _cancel(self, run_id):
        try:
            self.github.cancel(run_id)
            self.out(f"Cancelled GitHub run {run_id}.")
        except BridgeError as error:
            self.out(f"warning: could not cancel GitHub run {run_id}: {error}")

    def _cancel_unseen(self, ref, sha, known):
        """Cancel a run our push started when the bridge stops before it learns the run's id.

        A later push may use a branch with another base, so GitHub would not cancel it.
        """
        try:
            for run in self.github.runs(ref, sha):
                if run["id"] not in known and run.get("status") != "completed":
                    self._cancel(run["id"])
        except BridgeError as error:
            self.out(f"warning: could not look for a started run: {error}")

    def _rerun_failed(self, run):
        """Have GitHub run the failed jobs again; the new attempt, or None if none started."""
        try:
            self.github.rerun_failed(run["id"])
        except BridgeError as error:
            # GitHub may have taken the request all the same, so look for the attempt.
            self.out(f"warning: the request to rerun the failed jobs failed: {error}")
        seen, outage = False, None
        for _ in range(6):
            self.sleep(10)
            try:
                fresh = self.github.run(run["id"])
            except BridgeError as error:
                if not (is_transient_error(error) or is_briefly_tolerable_refusal(error)):
                    raise
                self.out(f"warning: could not read the run: {error}")
                if is_transient_error(error):
                    outage = error
                continue
            seen = True
            if (fresh.get("run_attempt") or 1) > (run.get("run_attempt") or 1):
                return fresh
        if not seen and outage is not None:
            raise outage  # Leave a possibly running attempt for the next bridge to adopt.
        self.out("warning: saw no new attempt of the failed jobs.")
        # One may still start unseen; nobody would read its result.
        self._cancel(run["id"])
        return None

    def _wait_for_new_run(self, ref, sha, known, *, deadline=None):
        if deadline is None:
            deadline = self.clock() + self.start_timeout
        failures = 0
        while True:
            try:
                runs = self.github.runs(ref, sha)
                failures = 0
            except BridgeError as error:
                if not is_transient_error(error):
                    raise
                now = self.clock()
                if now >= deadline:
                    raise
                failures += 1
                min_wait = max(0.0, float(error.retry_after or 0.0))
                delay = min(max(self._backoff_seconds(failures), min_wait), max(0.0, deadline - now))
                self.out(f"warning: could not list runs while waiting for a new run: {error} "
                         f"(retrying in {int(delay)}s)")
                if delay > 0:
                    self.sleep(delay)
                continue
            fresh = [run for run in runs
                     if run["id"] not in known
                     and (not run.get("head_sha") or run.get("head_sha") == sha)]
            if fresh:
                return max(fresh, key=lambda run: run["id"])
            if self.clock() >= deadline:
                raise BridgeError(f"no {WORKFLOW_PATH} run started for {ref} at {head_label(sha)}")
            self.sleep(min(10, max(0.0, deadline - self.clock())))

    def _wait_for_completion(self, run, timeout_seconds, max_timeout_seconds=None,
                             stall_timeout_seconds=None):
        if max_timeout_seconds is None:
            max_timeout_seconds = timeout_seconds
        if stall_timeout_seconds is None:
            stall_timeout_seconds = min(max_timeout_seconds, DEFAULT_STALL_TIMEOUT_MINUTES * 60)

        start_time = self.clock()
        last_time = start_time
        active_elapsed = 0.0
        stall_elapsed = 0.0
        jobs_readable = False
        last_fingerprint = None
        last_state = None
        last_summary = None
        settled_polls, told_to_end = 0, False
        outage_since, outage_failures, last_outage_error, min_retry_after = None, 0, None, 0.0
        refusal_since = None

        while True:
            now = self.clock()
            dt = max(0.0, now - last_time)
            last_time = now
            state = run.get("status")
            if state != last_state:
                self.out(f"GitHub run {run['id']}: {state}")
                last_state = state
            if state == "completed":
                return run, None, []

            jobs = None if outage_since is not None else self._poll_jobs(run["id"], allow_brief_refusal=True)
            aggregate = aggregate_job(run, jobs or [])
            if aggregate:
                # The verdict is there. What is left is a helper that ends in a moment, or one
                # that would wait up to 20 minutes for a Mac to find nothing to do.
                settled_polls += 1
                waiting = any(job.get("status") in QUEUED_STATUSES for job in jobs)
                if (waiting or settled_polls > 2) and verified(run, jobs) or settled_polls > 10:
                    return run, None, jobs
                if (waiting or settled_polls > 2) and not told_to_end:
                    # Red already. GitHub reruns failed jobs only once the run has ended.
                    self._cancel(run["id"])
                    told_to_end = True
            if jobs is not None:
                if has_active_job(run, jobs):
                    active_elapsed += dt
                fingerprint = (state, jobs_progress_fingerprint(jobs))
                if last_fingerprint is None or fingerprint != last_fingerprint:
                    last_fingerprint = fingerprint
                    stall_elapsed = 0.0
                elif jobs_readable:
                    # Only intervals with two readable endpoints demonstrate a stall.
                    stall_elapsed += dt
                summary = _jobs_status_summary(jobs)
                if summary and summary != last_summary:
                    self.out(f"GitHub run {run['id']} jobs: {summary}")
                    last_summary = summary
            elif outage_since is None:
                # During a network outage job states are unknown, so active_elapsed does not advance.
                if has_active_job(run, ()):
                    active_elapsed += dt

            total_elapsed = now - start_time
            jobs_readable = jobs is not None
            if total_elapsed >= max_timeout_seconds:
                if outage_since is not None:
                    raise BridgeError(
                        f"overall deadline reached ({int(total_elapsed // 60)}m / "
                        f"{int(max_timeout_seconds // 60)}m) while GitHub was unreachable: "
                        f"{last_outage_error}",
                        transient=True,
                    )
                reason = (f"total wall-clock limit reached "
                          f"({int(total_elapsed // 60)}m / {int(max_timeout_seconds // 60)}m)")
                return run, reason, jobs
            if active_elapsed >= timeout_seconds:
                if outage_since is not None:
                    raise BridgeError(
                        f"active execution limit reached ({int(active_elapsed // 60)}m / "
                        f"{int(timeout_seconds // 60)}m) while GitHub was unreachable: "
                        f"{last_outage_error}",
                        transient=True,
                    )
                reason = (f"active execution limit reached "
                          f"({int(active_elapsed // 60)}m / {int(timeout_seconds // 60)}m)")
                return run, reason, jobs
            if jobs_readable and stall_timeout_seconds > 0 and stall_elapsed >= stall_timeout_seconds:
                reason = (f"no job or step progress for "
                          f"{int(stall_elapsed // 60)}m (stall limit {int(stall_timeout_seconds // 60)}m)")
                return run, reason, jobs

            remaining_wall = max(0.0, max_timeout_seconds - (self.clock() - start_time))
            if outage_since is not None:
                remaining_outage = max(0.0, self.outage_timeout_seconds - (self.clock() - outage_since))
                if min_retry_after > remaining_wall:
                    if remaining_wall > 0:
                        self.sleep(remaining_wall)
                    continue
                if min_retry_after > remaining_outage:
                    if remaining_outage > 0:
                        self.sleep(remaining_outage)
                    raise last_outage_error
                delay = max(self._backoff_seconds(outage_failures), min_retry_after)
                sleep_for = min(delay, remaining_wall, remaining_outage)
            elif refusal_since is not None:
                remaining_refusal = max(0.0, self.brief_refusal_seconds - (self.clock() - refusal_since))
                caps = [self.poll_seconds, remaining_wall, remaining_refusal]
                if has_active_job(run, jobs or ()):
                    caps.append(max(0.0, timeout_seconds - active_elapsed))
                sleep_for = min(caps)
            else:
                caps = [self.poll_seconds, remaining_wall]
                if has_active_job(run, jobs or ()):
                    caps.append(max(0.0, timeout_seconds - active_elapsed))
                sleep_for = min(caps)

            if sleep_for <= 0 and remaining_wall <= 0:
                continue
            if sleep_for > 0:
                self.sleep(sleep_for)
            poll_started = self.clock()
            try:
                run = self.github.run(run["id"])
                if outage_since is not None:
                    # Do not charge the final outage backoff interval to active_elapsed on recovery.
                    last_time = self.clock()
                outage_since, outage_failures, last_outage_error, min_retry_after = None, 0, None, 0.0
                refusal_since = None
            except BridgeError as error:
                now_err = self.clock()
                if is_transient_error(error):
                    if outage_since is None:
                        outage_since = poll_started
                    outage_failures += 1
                    last_outage_error = error
                    min_retry_after = max(0.0, float(error.retry_after or 0.0))
                    refusal_since = None
                    if now_err - outage_since >= self.outage_timeout_seconds:
                        raise
                    next_delay = max(self._backoff_seconds(outage_failures), min_retry_after)
                    self.out(f"warning: could not read the run: {error} (retrying in {int(next_delay)}s)")
                elif is_briefly_tolerable_refusal(error):
                    outage_since, outage_failures, last_outage_error, min_retry_after = None, 0, None, 0.0
                    if refusal_since is None:
                        refusal_since = poll_started
                    if now_err - refusal_since >= self.brief_refusal_seconds:
                        raise
                    self.out(f"warning: could not read the run: {error}")
                else:
                    raise

    def _patiently(self, read, what, *, deadline=None, allow_brief_refusal=False):
        """What `read` returns, retried with growing backoff on transient errors."""
        outage_started, failures = None, 0
        refusal_started = None
        while True:
            poll_started = self.clock()
            try:
                return read()
            except BridgeError as error:
                now = self.clock()
                if is_transient_error(error):
                    if outage_started is None:
                        outage_started = poll_started
                    failures += 1
                    refusal_started = None
                    if now - outage_started >= self.outage_timeout_seconds:
                        raise
                    if deadline is not None and now >= deadline:
                        raise
                    min_wait = max(0.0, float(error.retry_after or 0.0))
                    delay = max(self._backoff_seconds(failures), min_wait)
                    remaining_outage = max(0.0, self.outage_timeout_seconds - (now - outage_started))
                    caps = [delay, remaining_outage]
                    if deadline is not None:
                        caps.append(max(0.0, deadline - now))
                    sleep_for = min(caps)
                    self.out(f"warning: could not read {what}: {error} (retrying in {int(sleep_for)}s)")
                    if sleep_for > 0:
                        self.sleep(sleep_for)
                elif allow_brief_refusal and is_briefly_tolerable_refusal(error):
                    outage_started, failures = None, 0
                    if refusal_started is None:
                        refusal_started = poll_started
                    if now - refusal_started >= self.brief_refusal_seconds:
                        raise
                    if deadline is not None and now >= deadline:
                        raise
                    remaining_refusal = max(0.0, self.brief_refusal_seconds - (now - refusal_started))
                    caps = [self.poll_seconds, remaining_refusal]
                    if deadline is not None:
                        caps.append(max(0.0, deadline - now))
                    sleep_for = min(caps)
                    self.out(f"warning: could not read {what}: {error}")
                    if sleep_for > 0:
                        self.sleep(sleep_for)
                else:
                    raise

    def _poll_jobs(self, run_id, *, allow_brief_refusal=True):
        try:
            return self.github.jobs(run_id)
        except BridgeError as error:
            if is_transient_error(error) or (allow_brief_refusal and is_briefly_tolerable_refusal(error)):
                self.out(f"warning: could not read the run's jobs: {error}")
                return None
            raise

    def _annotations(self, jobs):
        """Check-run annotations of the jobs that ran no step, keyed by job id."""
        found = {}
        for job in jobs:
            if job.get("steps") or job.get("conclusion") not in ("cancelled", "failure"):
                continue
            try:
                found[job.get("id")] = self.github.annotations(job.get("id"))
            except BridgeError as error:
                self.out(f"warning: could not read the annotations of '{job.get('name')}': {error}")
        return found

    def _print_failure(self, jobs, quiet_jobs=()):
        try:
            for job in jobs:
                self.out(f"Job '{job.get('name')}': {job.get('conclusion')}")
                for step in job.get("steps") or []:
                    if step.get("conclusion") not in ("success", "skipped", None):
                        self.out(f"  step '{step.get('name')}': {step.get('conclusion')}")
                if job.get("conclusion") == "failure" and job.get("id") not in quiet_jobs:
                    tail = self.github.job_log(job["id"]).splitlines()[-150:]
                    self.out(f"Last {len(tail)} log lines of '{job.get('name')}':")
                    for line in tail:
                        self.out(f"  {line}")
        except BridgeError as error:
            self.out(f"warning: could not read the failed job log: {error}")

    def _collect(self, run, download_dir, diagnosis=None, expected_sha=None, build_only=False,
                 beta=False, deadline=None):
        """Download the run's artifact; return (app archive verified, report lines)."""
        lines, archive_ok = [], False
        available = sorted(
            (a for a in self._patiently(
                lambda: self.github.artifacts(run["id"]), "the run's artifacts",
                deadline=deadline, allow_brief_refusal=True,
            ) if not a.get("expired")),
            key=lambda a: a.get("created_at") or "",
        )
        artifacts, units, published = _select_artifacts(available, run, build_only)
        if published and not artifacts:
            return False, ["The run's last attempt published no macOS artifact; "
                           "the one of an earlier attempt does not count."]
        if not artifacts:
            if diagnosis and diagnosis.kind == "runner_allocation":
                return False, ["The run published no macOS artifact: a job never got a runner."]
            return False, ["The run published no macOS artifact."]
        target = Path(download_dir) if download_dir else None
        for artifact in artifacts:
            payload = self._patiently(
                lambda url=artifact["archive_download_url"]: self.github.download(url),
                f"artifact {artifact.get('name', 'archive')}",
                deadline=deadline, allow_brief_refusal=True,
            )
            with zipfile.ZipFile(io.BytesIO(payload)) as bundle:
                names = {Path(name).name: name for name in bundle.namelist()}
                if target:
                    target.mkdir(parents=True, exist_ok=True)
                    bundle.extractall(target)
                sha_mismatch = False
                if expected_sha and "source-sha.txt" in names:
                    recorded_sha = bundle.read(names["source-sha.txt"]).decode("utf-8", "replace").strip()
                    if recorded_sha != expected_sha:
                        lines.append(f"source-sha.txt is {recorded_sha}, expected {expected_sha}.")
                        sha_mismatch = True
                if artifact not in units and APP_ARCHIVE in names and CHECKSUMS in names:
                    archive_bytes = bundle.read(names[APP_ARCHIVE])
                    digest = hashlib.sha256(archive_bytes).hexdigest()
                    listed = checksum_for(bundle.read(names[CHECKSUMS]).decode(), APP_ARCHIVE)
                    if listed == digest and not sha_mismatch:
                        beta_errors = []
                        if beta:
                            beta_errors = verify_beta_artifact(
                                bundle, names, archive_bytes,
                                expected_sha=expected_sha,
                                expected_run_number=run.get("run_number"),
                            )
                        if beta_errors:
                            lines.extend(beta_errors)
                        else:
                            archive_ok = True
                            lines.append(f"{APP_ARCHIVE} SHA-256: `{digest}`")
                    elif listed != digest:
                        lines.append(f"{APP_ARCHIVE} SHA-256 {digest} does not match {CHECKSUMS} ({listed}).")
                for extra in ("version.txt", "signing.txt"):
                    if extra in names:
                        text = bundle.read(names[extra]).decode("utf-8", "replace").strip()
                        lines.append(f"{extra}: {' '.join(text.split())}")
        if target:
            lines.append(f"Downloaded to {target}")
        return archive_ok, lines


def checksum_for(text, name):
    for line in text.splitlines():
        fields = line.split()
        if len(fields) >= 2 and Path(fields[-1].lstrip("*")).name == name:
            return fields[0].lower()
    return None


def with_base(ref, repo, main, sha):
    """Name in the branch the commit of Forgejo's main that `sha` stands on.

    The build marks a commit outside main as a test build, and the mirror's own main can be
    days behind. The base is part of the pushed history, so the hosted clone always has it.
    """
    source = Path(__file__).with_name("generate-macos-info-plist.py")
    spec = importlib.util.spec_from_file_location("generate_macos_info_plist", source)
    stamp = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(stamp)
    try:
        return f"{ref}-from-{stamp.fork_point(repo, main, sha)}"
    except stamp.VersionError as error:
        raise BridgeError(str(error)) from None


def run(args):
    if not SHA.match(args.sha):
        print(f"error: {args.sha!r} is not a full commit SHA", file=sys.stderr)
        return 2
    if not BRIDGE_REF.match(args.ref):
        print(f"error: the bridge branch must be under mac-ci/, not {args.ref!r}", file=sys.stderr)
        return 2
    token = os.environ.get("MAC_CI_GITHUB_TOKEN", "")
    forgejo = None
    if args.forgejo_status:
        if not args.forgejo_api or not os.environ.get("FORGEJO_TOKEN"):
            print("error: --forgejo-status needs --forgejo-api and FORGEJO_TOKEN", file=sys.stderr)
            return 2
        forgejo = Forgejo(args.forgejo_api, args.forgejo_repo, os.environ["FORGEJO_TOKEN"])
    if not token:
        # No status is posted: a missing credential says nothing about the commit.
        message = ("MAC_CI_GITHUB_TOKEN is not set, so this macOS-relevant change was not built. "
                   "A pull request from a fork gets no secrets: after a review, a maintainer pushes "
                   "its commits to a branch of this repository. "
                   "See 'Forgejo pull request check' in macos/README.md for the one-time setup.")
        write_summary(args.summary, [f"### macOS build of {args.sha}", message])
        print(f"error: {message}", file=sys.stderr)
        return 1
    try:
        ref = with_base(args.ref, args.repo, args.main, args.sha)
    except BridgeError as error:
        print(f"error: {error}", file=sys.stderr)
        write_summary(args.summary, [f"### macOS build of {args.sha}", f"Bridge error: {error}"])
        return 1
    max_timeout_minutes = args.max_timeout_minutes
    if max_timeout_minutes is None:
        max_timeout_minutes = (
            DEFAULT_MAX_TIMEOUT_MINUTES
            if args.timeout_minutes == DEFAULT_ACTIVE_TIMEOUT_MINUTES
            else args.timeout_minutes
        )
    bridge = Bridge(GitHub(args.github_repo, token, args.github_api), GitRemote(args.repo, args.remote),
                    poll_seconds=args.poll_seconds, forgejo=forgejo, tell_guard=Guard(args).tell)
    passed, report = bridge.run(
        args.sha, ref, args.timeout_minutes * 60, args.download_dir,
        max_timeout_seconds=max_timeout_minutes * 60,
        stall_timeout_seconds=args.stall_timeout_minutes * 60,
        beta=True if args.beta else None,
    )
    write_summary(args.summary, report)
    print("\n".join(report))
    return 0 if passed else 1


def write_summary(path, lines):
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write("\n\n".join(lines) + "\n")


def terminate(signum, _frame):
    # Turn a cancellation into SystemExit, so the bridge branch is cleaned up and the
    # GitHub run is cancelled on the way out.
    raise SystemExit(128 + signum)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    scope_parser = commands.add_parser("scope", help="does the change need a Mac build?")
    scope_parser.add_argument("--base", required=True,
                              help="base commit; empty or all zeros means none, which builds")
    scope_parser.add_argument("--head", required=True)
    scope_parser.add_argument("--repo", default=".")
    scope_parser.add_argument("--github-output", help="append relevant=true|false here")
    scope_parser.add_argument("--built-ref",
                              help="compare with the last commit that passed a Mac build through this "
                                   "bridge branch instead of --base; needs MAC_CI_GITHUB_TOKEN")
    run_parser = commands.add_parser("run", help="build a commit on a GitHub-hosted Mac")
    run_parser.add_argument("--sha", required=True, help="full commit SHA, present in --repo")
    run_parser.add_argument("--ref", required=True, help="bridge branch, for example mac-ci/pr-123")
    run_parser.add_argument("--repo", default=".")
    run_parser.add_argument("--main", default="origin/main",
                            help="Forgejo's main in --repo; a commit outside it becomes a marked test build")
    run_parser.add_argument("--remote", help="push URL of the mirror (default: its HTTPS URL)")
    run_parser.add_argument("--download-dir", help="extract the run's artifact here")
    run_parser.add_argument("--timeout-minutes", type=int, default=DEFAULT_ACTIVE_TIMEOUT_MINUTES,
                            help="active execution timeout in minutes, excluding pure queue time")
    run_parser.add_argument("--max-timeout-minutes", type=int, default=None,
                            help=f"hard wall-clock timeout in minutes including queue time "
                                 f"(default: {DEFAULT_MAX_TIMEOUT_MINUTES} with default --timeout-minutes)")
    run_parser.add_argument("--stall-timeout-minutes", type=int, default=DEFAULT_STALL_TIMEOUT_MINUTES,
                            help="cancel if no job or step state changes for this many minutes")
    run_parser.add_argument("--poll-seconds", type=int, default=30)
    run_parser.add_argument("--summary", default=os.environ.get("GITHUB_STEP_SUMMARY"),
                            help="append a Markdown report here (default: $GITHUB_STEP_SUMMARY)")
    run_parser.add_argument("--forgejo-status", action="store_true",
                            help=f"post the result as the '{STATUS_CONTEXT}' commit status")
    run_parser.add_argument("--forgejo-api", help="Forgejo API base URL, ending in /api/v1")
    run_parser.add_argument("--forgejo-repo", default="BeFeast/ok-player")
    run_parser.add_argument("--beta", action="store_true",
                            help="enforce Beta SHA, build number, and channel checks on the artifact "
                                 "(enabled automatically for mac-ci/main-from-<sha>)")
    release_parser = commands.add_parser("release", help="started by run: cancel its GitHub run if it is killed")
    release_parser.add_argument("--sha", required=True)
    for command in (scope_parser, run_parser, release_parser):
        command.add_argument("--github-repo", default="BeFeast/ok-player")
        command.add_argument("--github-api", default="https://api.github.com", help="GitHub REST API base URL")
    args = parser.parse_args(argv[1:])
    # A CI log should show progress while the bridge waits, not only when it exits.
    sys.stdout.reconfigure(line_buffering=True)
    if args.command == "scope":
        return scope(args)
    if args.command == "release":
        return release(args)
    args.remote = args.remote or f"https://github.com/{args.github_repo}.git"
    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGINT, terminate)
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
