#!/usr/bin/env bash
# The Pages deploy replaces the whole site and is what delivers Windows updates. It must
# therefore depend on nothing but GitHub-hosted runners (issue #1518: it once waited on a
# retired builder until GitHub cancelled it), and it must still contain every part of the
# site, including the frozen APT archive, which is copied with its original signatures and
# never rebuilt or signed here.
#
# "A step mentions the script" is not the same as "a step runs the script":
# `echo verify-apt-repo.sh disabled` mentions it. So the assertions below parse
# each run: block into commands and look at what is actually being executed.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WF="$ROOT/.github/workflows/publish-update-feeds.yml"

python3 - "$WF" <<'PY'
import os, re, shlex, sys, yaml

wf = yaml.safe_load(open(sys.argv[1]))
jobs = wf["jobs"]
fail = []

def commands(run):
    """Every command a run: block executes, as token lists."""
    for raw in (run or "").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        # Only unconditionally executed commands count. A step written as
        # `false && ./scripts/verify-apt-repo.sh` mentions the verifier and
        # parses as a command, yet can never run it, so anything guarded by
        # a preceding && or || is deliberately not credited.
        head = re.split(r"&&|\|\|", line)[0]
        for part in re.split(r";|\|", head):
            try:
                tokens = shlex.split(part)
            except ValueError:
                continue
            # Skip leading VAR=value assignments and common prefixes, so
            # `sudo ./scripts/x.sh` and `FOO=1 ./scripts/x.sh` still count.
            i = 0
            while i < len(tokens) and re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", tokens[i]):
                i += 1
            while i < len(tokens) and tokens[i] in ("sudo", "env", "bash", "sh", "exec"):
                i += 1
            if i < len(tokens):
                yield tokens[i:]

def step_running(job, script):
    """Index of the first step that always executes <script>, or -1."""
    for i, step in enumerate(job.get("steps", [])):
        if "if" in step or step.get("continue-on-error"):
            continue
        if any(os.path.basename(t[0]) == script for t in commands(step.get("run"))):
            return i
    return -1

def step_using(job, action):
    for i, step in enumerate(job.get("steps", [])):
        if step.get("uses", "").split("@")[0] == action:
            return i
    return -1

# 1. Every job runs on a hosted runner. A job waiting for a runner that does not exist does
#    not fail; it sits in the queue for a day and takes the Windows feed with it.
for name, job in jobs.items():
    if job.get("runs-on") != "ubuntu-latest":
        fail.append(f"{name} must run on ubuntu-latest, got {job.get('runs-on')!r}")

    # 2. No signing path. Hosted runners never see the key, and no archive is generated here.
    if "INFISICAL" in yaml.safe_dump(job):
        fail.append(f"{name} references the signing-key credentials")
    if any(os.path.basename(t[0]) == "build-apt-repo.sh"
           for step in job.get("steps", []) for t in commands(step.get("run"))):
        fail.append(f"{name} builds an APT archive; the published one is frozen and only carried over")

pub = jobs.get("publish-feeds")
if pub is None:
    fail.append("publish-feeds job is gone")
else:
    upload = step_using(pub, "actions/upload-pages-artifact")
    deploy = step_using(pub, "actions/deploy-pages")
    if not 0 <= upload < deploy:
        fail.append("the site must be uploaded and then deployed")

    # 3. The deploy replaces the whole site, so each part must be in it before the upload, and
    #    a part that could not be produced must stop the deploy.
    for script in ("build-win-feed.sh", "build-linux-feed.sh", "mirror-apt-archive.sh"):
        if not 0 <= step_running(pub, script) < upload:
            fail.append(f"{script} must always run before the site is uploaded")

if fail:
    for f in fail:
        print("FAIL:", f, file=sys.stderr)
    raise SystemExit(1)

print("ok: hosted runners only, no signing path, and both feeds plus the signed APT archive "
      "are in the site before it is deployed")
PY
