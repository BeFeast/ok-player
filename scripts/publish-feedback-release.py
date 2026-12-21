#!/usr/bin/env python3
"""Publish a reviewed OK Player milestone. Never run from untrusted PR jobs."""
import http.client
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
proof = runpy.run_path(str(ROOT / "scripts/feedback-release.py"))
require = proof["require"]


def decode(data):
    require(len(data) <= 4096)
    obj = json.loads(data, object_pairs_hook=proof["unique_fields"])
    require(isinstance(obj, dict))
    return obj


def progress(token, body):
    # Keep the admin header on one HTTPS origin, without redirect handling.
    conn = http.client.HTTPSConnection("pomoi.co", timeout=15)
    try:
        conn.request("POST", "/api/admin/feedback/ok-player/progress", json.dumps(body),
                     {"Authorization": "Bearer " + token, "Content-Type": "application/json",
                      "Cache-Control": "no-store"})
        response = conn.getresponse()
        require(response.status == 200 and response.headers.get_content_type() == "application/json")
        return decode(response.read(4097))
    finally:
        conn.close()


def publish(review, repo, read, verifier, post):
    require(set(review) == {"fix", "platform", "channel"})
    fix = review["fix"]
    proof["validate_fix"](fix)
    lookup = dict(issue_number=fix["issue_number"], action="status")
    current = post(lookup)
    report = current.get("report")
    require(isinstance(report, dict) and current.get("state") == "in-progress")
    status = {k: v for k, v in current.items() if k != "report"}
    evidence = proof["prepare"](dict(fix=fix, report=report, status=status), repo, read, verifier)
    require(all(evidence[k] == review[k] for k in ("platform", "channel")))
    request = evidence["request"]

    def confirm(reply):
        require(type(reply.get("issue_number")) is int and reply["issue_number"] == fix["issue_number"]
                and type(reply.get("revision")) is int and reply["revision"] == fix["revision"] + 1
                and reply.get("state") == "available" and reply.get("version") == request["version"])

    try:
        reply = post(request)
    except (OSError, http.client.HTTPException):
        # A dropped reply may follow a committed write. Never send a second
        # mutation or advance the expected revision to resolve uncertainty.
        pass
    else:
        confirm(reply)
    observed = post(lookup)
    confirm(observed)
    require(observed.get("report") == report)
    return dict(evidence, available_revision=observed["revision"])


def main():
    if sys.argv[1:] != ["--apply"]:
        raise SystemExit("Expected --apply, a reviewed mapping on stdin and an admin credential on fd 3.")
    # Close the input descriptor before launching any verification tools.
    with os.fdopen(3, "rb") as stream:
        raw = stream.read(4097)
    token = raw.rstrip(b"\r\n").decode("ascii")
    require(len(raw) <= 4096 and token and token.isprintable() and " " not in token)
    review = decode(sys.stdin.buffer.read(4097))
    common = proof["common"]
    with tempfile.TemporaryDirectory() as directory:
        keyring = ROOT / "rust/packaging/linux/ok-player-archive-keyring.asc"
        verifier = common.Verifier(Path(directory), keyring)
        result = publish(review, ROOT, common.fetch, verifier, lambda body: progress(token, body))
        print(json.dumps(result))


if __name__ == "__main__":
    try:
        main()
    except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError, RecursionError,
            subprocess.CalledProcessError):
        raise SystemExit("Availability unconfirmed. Check current status before any new attempt.") from None
