#!/usr/bin/env python3
"""Say whether a check already passed on the exact source this run is about to test.

ci-head-already-passed.py --edited SHA WORKFLOW JOB
    A pull request `edited` event (title or body) must re-run the declaration gates, but
    the build and tests are evidence about the head commit, not about the description.
    The steps of the other runs of JOB on SHA decide, newest first (see edit_decision):
      it was built and tested   prints `reused=true`
      a run is building it now  exits 1 at once. That run posts to the same check when it
                                finishes, after reading the title and body again
      nothing usable            prints `reused=false`: this run builds
    An API problem exits 1 too: building could repeat a build that is already running.

ci-head-already-passed.py --merged SHA CONTEXT
    A push to main. SHA must be the commit that merged a pull request, by any merge style,
    and its git tree must be identical to the tree of that pull request's head. Forgejo
    runs a pull request with the workflow file of its head commit, and that file is part
    of the tree, so an identical tree means the same source was tested by the same
    workflow.

    The newest finished status of CONTEXT on the head decides: only a success is reused.
    Any doubt (a commit that merged no pull request, a different tree, an API problem)
    prints `reused=false`: the run then builds, so a failure here can only cost time.

The answer goes to $GITHUB_OUTPUT. Neither mode reports a success nobody produced.
"""
import json
import os
import subprocess
import sys
from urllib.parse import quote, urlencode, urlparse
from urllib.request import Request, urlopen

# Steps of the job in .forgejo/workflows/rust.yml. The first one is the first check of the
# source; the last one runs only when every such check passed.
SOURCE_START = "Format"
SOURCE_PASSED = "Source checks passed"
UNFINISHED = ("waiting", "running", "blocked")


def head_passed(statuses, context):
    """Newest-first statuses: the newest finished one for context decides."""
    for status in statuses:
        if not isinstance(status, dict) or status.get("context") != context:
            continue
        state = status.get("status") or status.get("state")
        if state in ("pending", "skipped"):
            # This run's own status, another run still going, or a run that tested nothing:
            # a title or body edit skips the smokes on a head that already has their result.
            continue
        return state == "success"
    return False


def merged_head(sha, get, root="."):
    """The head of the pull request that sha merged, if that head has the same tree."""
    def git(*args):
        return subprocess.run(["git", "-C", root, *args], check=True, text=True,
                              stdout=subprocess.PIPE).stdout.split()

    pull = get(f"commits/{sha}/pull")
    if pull["merged"] is not True or pull["merge_commit_sha"] != sha:
        raise ValueError(f"{sha} is not the merge commit of a pull request")
    head = pull["head"]["sha"]
    # Trees come from git: the Forgejo API reports the commit id as a commit's tree id.
    git("fetch", "--quiet", "--no-tags", "origin", f"refs/pull/{int(pull['number'])}/head")
    tree, head_tree = git("rev-parse", f"{sha}^{{tree}}", f"{head}^{{tree}}")
    if tree != head_tree:
        raise ValueError(f"tree {tree} is not tree {head_tree} of the merged head {head}")
    return head


def edit_decision(runs, job_of):
    """"passed", "building" or "build" for a title or body edit.

    runs are the pull request runs of one commit, newest first; job_of(run) is the job
    with its steps. Every edit run of a commit shares one concurrency group, so an
    unfinished one is this run itself or is queued behind it: it builds nothing.
    """
    for run in runs:
        edited = json.loads(run["event_payload"]).get("action") == "edited"
        if edited and run["status"] in UNFINISHED:
            continue
        job = job_of(run)
        steps = {step["name"]: step.get("conclusion") or step["status"]
                 for step in job.get("steps") or []}
        if steps.get(SOURCE_PASSED) == "success":
            return "passed"
        if job["status"] in UNFINISHED:
            return "building"
        if job["status"] == "failure" and steps.get(SOURCE_START) in ("success", "failure"):
            return "build"
        # Cancelled, or stopped before it looked at the source: an older run may know.
    return "build"


def edited(sha, workflow, job_name, get):
    def job_of(run):
        jobs = get(f"actions/runs/{int(run['id'])}/jobs")
        job, = [job for job in jobs if job["name"] == job_name]
        return get(f"actions/jobs/{int(job['id'])}")

    # Not `event=pull_request` in the query: Forgejo files the run of a later push to the
    # branch under another event and leaves it out, though it reports it as pull_request.
    query = urlencode({"head_sha": sha, "workflow_id": workflow, "limit": 50})
    runs = [run for run in get(f"actions/runs?{query}")["workflow_runs"]
            if run["event"] == "pull_request"]
    decision = edit_decision(runs, job_of)
    if decision == "building":
        raise SystemExit(
            f"Not a test failure: another run is still building {sha}. This run only read the "
            "title and body, and does not build the commit a second time. The other run "
            "replaces this result when it finishes.")
    if decision == "build":
        checkout = subprocess.run(["git", "rev-parse", "HEAD"], check=True, text=True,
                                  stdout=subprocess.PIPE).stdout.strip()
        if checkout != sha:
            # Edited while a push arrived: the checks would test one commit and report on
            # another. The push has a run of its own.
            raise SystemExit(f"checked out {checkout}, but the check belongs to {sha}")
    return decision == "passed"


def main():
    arguments = sys.argv[1:]
    if (arguments[:1], len(arguments)) not in ((["--edited"], 4), (["--merged"], 3)):
        raise SystemExit("usage: ci-head-already-passed.py --edited SHA WORKFLOW JOB\n"
                         "       ci-head-already-passed.py --merged SHA CONTEXT")
    mode, sha, *names = arguments
    try:
        api = os.environ["FORGEJO_API_URL"].rstrip("/")
        if urlparse(api).scheme != "https":
            raise ValueError("Forgejo API requires HTTPS")
        if len(sha) != 40 or any(c not in "0123456789abcdef" for c in sha):
            raise ValueError("head is not a full commit id")
        repository = quote(os.environ["GITHUB_REPOSITORY"])

        def get(path):
            request = Request(
                f"{api}/repos/{repository}/{path}",
                headers={"Authorization": f"token {os.environ['FORGEJO_TOKEN']}"},
            )
            with urlopen(request, timeout=30) as response:
                return json.load(response)

        if mode == "--edited":
            reused = edited(sha, *names, get)
        else:
            sha = merged_head(sha, get)
            statuses = get(f"commits/{sha}/statuses?limit=50")
            reused = isinstance(statuses, list) and head_passed(statuses, *names)
        print(f"{names[-1]} on {sha}: {'success' if reused else 'no success to reuse'}",
              file=sys.stderr)
    except Exception as error:  # noqa: BLE001 - never a success by accident
        if mode == "--edited":
            raise SystemExit("Not a test failure: could not learn whether another run builds "
                             f"this commit ({error}). Run this job again.") from error
        print(f"source evidence lookup failed, building: {error}", file=sys.stderr)
        reused = False
    print(f"reused={'true' if reused else 'false'}")


if __name__ == "__main__":
    main()
