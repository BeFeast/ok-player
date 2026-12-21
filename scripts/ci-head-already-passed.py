#!/usr/bin/env python3
"""Say whether a check already passed on the exact source this run is about to test.

ci-head-already-passed.py SHA CONTEXT
    A pull request `edited` event (title or body) must re-run the declaration gates, but
    the build and tests are evidence about the head commit, not about the description.

ci-head-already-passed.py --merged SHA CONTEXT
    A push to main. SHA must be a merge commit whose git tree is identical to the tree of
    the pull request head it merged. Forgejo runs a pull request with the workflow file of
    its head commit, and that file is part of the tree, so an identical tree means the
    same source was tested by the same workflow.

The newest finished status of CONTEXT on the head decides: only a success is reused.
Prints `reused=true` or `reused=false` for $GITHUB_OUTPUT. Any doubt (another kind of
commit, a different tree, an API problem) prints `reused=false`: the run then builds as
usual, so a failure here can only cost time, never skip evidence.
"""
import json
import os
import subprocess
import sys
from urllib.parse import quote, urlparse
from urllib.request import Request, urlopen


def head_passed(statuses, context):
    """Newest-first statuses: the newest finished one for context decides."""
    for status in statuses:
        if not isinstance(status, dict) or status.get("context") != context:
            continue
        state = status.get("status") or status.get("state")
        if state == "pending":
            continue  # this run's own status, or another run still going
        return state == "success"
    return False


def merged_head(sha, root="."):
    """The pull request head merged by sha, if main got exactly its tree."""
    def git(*args):
        return subprocess.run(["git", "-C", root, *args], check=True, text=True,
                              stdout=subprocess.PIPE).stdout.split()

    commits = git("rev-list", "--parents", "--max-count=1", sha)
    if len(commits) != 3:
        raise ValueError(f"{sha} is not a merge of one head")
    merge_tree, head_tree = git("rev-parse", f"{sha}^{{tree}}", f"{commits[2]}^{{tree}}")
    if merge_tree != head_tree:
        raise ValueError(f"tree {merge_tree} is not the merged head's tree {head_tree}")
    return commits[2]


def main():
    arguments = sys.argv[1:]
    merged = arguments[:1] == ["--merged"]
    if merged:
        del arguments[0]
    if len(arguments) != 2:
        raise SystemExit("usage: ci-head-already-passed.py [--merged] SHA CONTEXT")
    sha, context = arguments
    try:
        api = os.environ["FORGEJO_API_URL"].rstrip("/")
        if urlparse(api).scheme != "https":
            raise ValueError("Forgejo API requires HTTPS")
        if len(sha) != 40 or any(c not in "0123456789abcdef" for c in sha):
            raise ValueError("head is not a full commit id")
        if merged:
            sha = merged_head(sha)
        repository = os.environ["GITHUB_REPOSITORY"]
        request = Request(
            f"{api}/repos/{quote(repository)}/commits/{sha}/statuses?limit=50",
            headers={"Authorization": f"token {os.environ['FORGEJO_TOKEN']}"},
        )
        with urlopen(request, timeout=30) as response:
            statuses = json.load(response)
        reused = isinstance(statuses, list) and head_passed(statuses, context)
        print(f"{context} on {sha}: {'reused' if reused else 'no finished success'}", file=sys.stderr)
    except Exception as error:  # noqa: BLE001 - fail towards a full build
        print(f"source evidence lookup failed, building: {error}", file=sys.stderr)
        reused = False
    print(f"reused={'true' if reused else 'false'}")


if __name__ == "__main__":
    main()
