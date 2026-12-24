#!/usr/bin/env python3
"""Say whether a check already passed on the exact source this run is about to test.

ci-head-already-passed.py SHA CONTEXT
    A pull request `edited` event (title or body) must re-run the declaration gates, but
    the build and tests are evidence about the head commit, not about the description.

ci-head-already-passed.py --merged SHA CONTEXT
    A push to main. SHA must be the commit that merged a pull request, by any merge style,
    and its git tree must be identical to the tree of that pull request's head. Forgejo
    runs a pull request with the workflow file of its head commit, and that file is part
    of the tree, so an identical tree means the same source was tested by the same
    workflow.

The newest finished status of CONTEXT on the head decides: only a success is reused.
Prints `reused=true` or `reused=false` for $GITHUB_OUTPUT. Any doubt (a commit that merged
no pull request, a different tree, an API problem) prints `reused=false`: the run then
builds as usual, so a failure here can only cost time, never skip evidence.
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
        repository = quote(os.environ["GITHUB_REPOSITORY"])

        def get(path):
            request = Request(
                f"{api}/repos/{repository}/{path}",
                headers={"Authorization": f"token {os.environ['FORGEJO_TOKEN']}"},
            )
            with urlopen(request, timeout=30) as response:
                return json.load(response)

        if merged:
            sha = merged_head(sha, get)
        statuses = get(f"commits/{sha}/statuses?limit=50")
        reused = isinstance(statuses, list) and head_passed(statuses, context)
        print(f"{context} on {sha}: {'success' if reused else 'no success to reuse'}",
              file=sys.stderr)
    except Exception as error:  # noqa: BLE001 - fail towards a full build
        print(f"source evidence lookup failed, building: {error}", file=sys.stderr)
        reused = False
    print(f"reused={'true' if reused else 'false'}")


if __name__ == "__main__":
    main()
