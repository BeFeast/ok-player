#!/usr/bin/env python3
"""Prepare an OK Player feedback milestone from reviewed input and a public signed update.

Read JSON on stdin. Only the release operator supplies the issue-to-fix mapping
and the fresh admin status. Never derive either from user text or a PR title.
This tool has no tracker or admin credentials and performs no writes to a service.
"""
import json
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
mac = runpy.run_path(str(ROOT / "scripts/publish-macos-beta.py"))
common = mac["appimage_publisher"]()


def require(condition):
    if not condition:
        raise ValueError("Insufficient matching release evidence")


def unique_fields(pairs):
    result = dict(pairs)
    require(len(pairs) == len(result))
    return result


def check_history(repo, reported, fixed, released):
    git = ["git", "--no-replace-objects", "-C", repo]
    require(subprocess.check_output(git + ["rev-parse", "--is-shallow-repository"]).strip() == b"false")
    revisions = subprocess.check_output(
        git + ["rev-list", "--first-parent", "refs/remotes/origin/main"], text=True
    ).splitlines()
    require(revisions.index(released) <= revisions.index(fixed) < revisions.index(reported))


def mac_version(release, running, read, verifier):
    build = release["build"]
    order = mac["build_order"]
    require(order(running) < order(build) and max(*order(running), *order(build)) < 2**64)
    version = release["version"]
    require(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version)
            and all(int(n) < 2**64 for n in version.split(".")))
    prefix = f"{mac['PREFIX']}/builds/{build}"
    filename = mac["FILENAME"]
    require(release["filename"] == filename and release["key"] == f"{prefix}/{filename}")
    meta = {k: release[k] for k in ("build", "source", "version", "filename", "size", "sha256")}
    provenance = read(f"{prefix}/provenance.json", limit=65536)
    require(provenance == common.encode(meta) and common.digest(provenance) == release["provenance_sha256"])
    image = read(release["key"], limit=release["size"])
    require(len(image) == release["size"] and common.digest(image) == release["sha256"])
    verifier.verify(image, read(release["key"] + ".sig"))
    return f"{version}+{build}"


def validate_fix(fix):
    require(isinstance(fix, dict) and set(fix) == {"issue_number", "source", "release", "revision"})
    require(type(fix["issue_number"]) is int and 0 < fix["issue_number"] < 2**63)
    require(type(fix["revision"]) is int and 0 < fix["revision"] < 2**31 - 1)
    require(all(isinstance(fix[k], str) and re.fullmatch("[a-f0-9]{40}", fix[k])
                for k in ("source", "release")))


def prepare(job, repo, read, verifier):
    require(set(job) == {"report", "fix", "status"})
    report, fix, status = job["report"], job["fix"], job["status"]
    require(set(report) == {"app", "issue_number", "os", "arch", "channel", "source", "build"}
            and report["app"] == "ok-player")
    validate_fix(fix)
    require(set(status) <= {"issue_number", "revision", "state", "at"} and status["state"] == "in-progress")
    issue, revision = fix["issue_number"], fix["revision"]
    require(all(type(row["issue_number"]) is int and row["issue_number"] == issue for row in (report, status)))
    require(type(status["revision"]) is int and status["revision"] == revision)
    require(re.fullmatch("[a-f0-9]{40}", report["source"]))
    check_history(repo, report["source"], fix["source"], fix["release"])

    target = report["os"], report["arch"], report["channel"]
    if target == ("macOS", "aarch64", "beta"):
        prefix, platform, channel = mac["PREFIX"], "macos-arm64", "beta"
    elif target[:2] == ("linux", "x86_64") and report["channel"] in common.CHANNELS:
        prefix, platform, channel = common.PREFIX, "linux-appimage", report["channel"]
    else:
        raise ValueError("Unknown feedback update target")

    key = common.channel_key(channel, prefix)
    manifest = read(key)
    verifier.verify(manifest, read(common.channel_signature_key(channel, manifest, prefix)))
    release = json.loads(manifest)
    require(set(release) == {"schema", "channel", "platform", "fingerprint", "source", "key",
                             "provenance_sha256", "sha256", "size", "version", "build", "filename"})
    require(manifest == common.encode(release) and type(release["schema"]) is int and release["schema"] == 1
            and release["fingerprint"] == common.FINGERPRINT and release["platform"] == platform
            and release["channel"] == channel and release["source"] == fix["release"]
            and type(release["size"]) is int and 1024 <= release["size"] <= 512 * 1024 * 1024)
    if platform == "macos-arm64":
        version = mac_version(release, report["build"], read, verifier)
    else:
        running = re.fullmatch(r"0\.11\.0-beta\.0\.([1-9][0-9]*)", report["build"])
        require(running and type(release["build"]) is int and int(running[1]) < release["build"] < 2**64)
        common.payload(read, release, channel, verifier)
        version = release["version"]
    require(len(version) <= 64 and read(key) == manifest)
    return dict(platform=platform, channel=channel, source=release["source"], sha256=release["sha256"],
                fix=fix["source"], request=dict(issue_number=issue, revision=revision,
                                               action="available", version=version))


if __name__ == "__main__":
    try:
        data = sys.stdin.buffer.read(16385)
        require(len(data) <= 16384)
        with tempfile.TemporaryDirectory() as directory:
            keyring = ROOT / "rust/packaging/linux/ok-player-archive-keyring.asc"
            verifier = common.Verifier(Path(directory), keyring)
            print(json.dumps(prepare(json.loads(data, object_pairs_hook=unique_fields), ROOT, common.fetch, verifier)))
    except (OSError, ValueError, TypeError, KeyError, RecursionError, subprocess.CalledProcessError):
        raise SystemExit("Feedback release could not be verified.") from None
