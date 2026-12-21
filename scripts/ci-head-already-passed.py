#!/usr/bin/env python3
"""Say whether this job already passed on the exact head commit.

A pull request `edited` event (title or body) must re-run the declaration
gates, but the source build and tests are evidence about the head commit, not
about the description. When the newest finished status of this job's check on
the same head is a success, the edit run reuses it instead of rebuilding.

Prints `reused=true` or `reused=false` for $GITHUB_OUTPUT. Any API problem
prints `reused=false`: the run then builds as usual, so a failure here can only
cost time, never skip evidence.
"""
import json
import os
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


def main():
    if len(sys.argv) != 3:
        raise SystemExit("usage: ci-head-already-passed.py HEAD_SHA CONTEXT")
    sha, context = sys.argv[1], sys.argv[2]
    try:
        api = os.environ["FORGEJO_API_URL"].rstrip("/")
        if urlparse(api).scheme != "https":
            raise ValueError("Forgejo API requires HTTPS")
        if len(sha) != 40 or any(c not in "0123456789abcdef" for c in sha):
            raise ValueError("head is not a full commit id")
        repository = os.environ["GITHUB_REPOSITORY"]
        request = Request(
            f"{api}/repos/{quote(repository)}/commits/{sha}/statuses?limit=50",
            headers={"Authorization": f"token {os.environ['FORGEJO_TOKEN']}"},
        )
        with urlopen(request, timeout=30) as response:
            statuses = json.load(response)
        reused = isinstance(statuses, list) and head_passed(statuses, context)
    except Exception as error:  # noqa: BLE001 - fail towards a full build
        print(f"source evidence lookup failed, building: {error}", file=sys.stderr)
        reused = False
    print(f"reused={'true' if reused else 'false'}")


if __name__ == "__main__":
    main()
