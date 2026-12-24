#!/usr/bin/env python3
"""The checks of the job "Linux smokes", split between machines of the build queue.

The list of checks is the job itself in .forgejo/workflows/rust.yml: every step that calls
ci-check.sh. A new check there is in one of the parts without an edit here.

  ci-smokes.py plan PARTS       prints which part runs what
  ci-smokes.py run PART PARTS   runs one part on this machine, the way the job would

A part runs the steps it was given and, before them, what they need (`--needs` and
`--provides` of ci-check.sh): packages, toolchain, the player. So these run on several
machines, and every other check on exactly one. `run` prints a line right after each step.
ci-rust-queue.py compares them with the workflow of its own checkout:

  okp-smoke: passed|failed|not run<TAB>SECONDS<TAB>STEP NAME
"""
import itertools
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ".forgejo/workflows/rust.yml"
LINE = re.compile(r"^okp-smoke: (passed|failed|not run)\t(\d+)\t(.+)$", re.MULTILINE)
# Seconds on a machine of the queue, for an even split. A step without a line counts as
# DEFAULT: a wrong number costs time, never a check.
DEFAULT = 3
SECONDS = {
    "Install Linux dependencies": 90,
    "Every check runs policy tests": 25,
    "Painted-window capture wait recovers only from a late first paint": 6,
    "APT repository generator policy tests": 38,
    "Wayland aiming harness delivers or refuses": 15,
    "Install Rust toolchain": 10,
    "Signed AppImage updater transaction tests": 11,
    "Install Velopack CLI": 6,
    "Velopack pack resolves the candidate channel artifacts": 15,
    "Native file dialog result smoke": 30,
    "Toast behaviour under a virtual display": 130,
    "Window geometry diagnostic under a virtual display": 17,
    "Video click play/pause latency and double-click under a virtual display": 15,
    "Continue-watching shelf stays a grid under a virtual display": 11,
    "Settings opens About whole and on one grid under a virtual display": 27,
    "Idle canvas survives a narrow window and gives its geometry back": 100,
    "Playback OSC reflows instead of clipping at a narrow window": 90,
    "Volume thumb follows the pointer under a virtual display": 89,
    "Chrome icons come out of the binary, not the host icon theme": 15,
    "A file watched to the end reopens at the beginning": 37,
    "Up Next comes back paused after the player is closed": 16,
    "Auto-advance plays a folder in order and returns to idle": 9,
    "Chapters panel renders the session view for real media": 9,
    "Lyrics render the session view for real audio": 11,
    "Lyrics online lookup goes through the session against a fake LRCLIB": 13,
    "Screenshots save and copy through the session coordinator": 8,
    "Media Information renders the session sheet for real media": 8,
    "Open URL follows the session resolver's plan": 20,
    "Replay cache saves through the session coordinator": 11,
    "Seek hover updates a stationary GTK card with a decoded session frame": 10,
    "Export Clip encodes and cancels through the session coordinator": 9,
    "Save video downloads through the session worker": 7,
    "Real playback hands off from the stream to the saved file": 325,
}
# What Cargo builds for a step, on top of SECONDS and once on a machine: steps that share a
# build belong together.
PLAYER, TESTS = ("the player's crates", 130), ("the tests of the player", 40)
UPDATER = ("the signed updater", 80)
BUILDS = {
    "Build the player": [PLAYER],
    "Toast behaviour under a virtual display": [PLAYER, TESTS],
    "Velopack pack resolves the candidate channel artifacts": [PLAYER, TESTS],
    "Build the signed updater": [UPDATER],
}


def cost(names):
    """How long a machine takes for these steps, about."""
    builds = {build for name in names for build in BUILDS.get(name, [])}
    return sum(SECONDS.get(name, DEFAULT) for name in names) + sum(seconds for _, seconds in builds)


def checks(root=ROOT):
    """The steps of the job that call ci-check.sh, in order."""
    import yaml
    job = yaml.load((Path(root) / WORKFLOW).read_text(encoding="utf-8"),
                    Loader=yaml.BaseLoader)["jobs"]["smokes"]
    found = []
    for step in job["steps"]:
        run = step.get("run", "")
        if "ci-check.sh" not in run or "ci-check.sh --report" in run:
            continue
        needs, provides = (re.search(rf"ci-check\.sh (?:--\w+ \S+ )*{option} (\S+)", run)
                           for option in ("--needs", "--provides"))
        found.append({"name": step["name"], "run": run,
                      "env": {**job.get("env", {}), **step.get("env", {})},
                      "directory": step.get("working-directory", "."),
                      "needs": needs and needs[1], "provides": provides and provides[1]})
    names = [step["name"] for step in found]
    if not found or len(set(names)) != len(names):
        raise ValueError(f"{WORKFLOW}: the checks of the smokes need names of their own: {names}")
    providers = {step["provides"] for step in found}
    lost = [step["name"] for step in found if step["needs"] and step["needs"] not in providers]
    if lost:
        raise ValueError(f"{WORKFLOW}: nothing provides what these steps need: {lost}")
    return found


def required(step, steps):
    """The steps that provide what this one needs, directly or not."""
    if not step["needs"]:
        return set()
    provider = next(other for other in steps if other["provides"] == step["needs"])
    return {provider["name"], *required(provider, steps)}


def plan(steps, parts):
    """The steps of each part in the order of the job. Together they are all the steps."""
    if parts < 1:
        raise ValueError("at least one part")

    # A provider is no check of its own: it comes with what needs it.
    chains = {step["name"]: {step["name"], *required(step, steps)} for step in steps
              if not any(other["needs"] == step["provides"] for other in steps if step["provides"])}
    shares = [[] for _ in range(parts)]

    def length(share):
        return cost(set().union(*(chains[name] for name in share)))

    # The longest first, each where the part then ends soonest.
    for name in sorted(chains, key=lambda name: (-cost(chains[name]), name)):
        min(shares, key=lambda share: length([*share, name])).append(name)
    # That spreads the builds over all machines. Move one check, or exchange two, while the
    # longer of the two parts gets shorter.
    improved = True
    while improved:
        improved = False
        for one, other in itertools.permutations(shares, 2):
            for out, back in itertools.product(list(one), [None, *other]):
                if out not in one or back is not None and back not in other:
                    continue
                left = [name for name in one if name != out] + ([back] if back else [])
                right = [name for name in other if name != back] + [out]
                now = sorted((length(one), length(other)), reverse=True)
                if sorted((length(left), length(right)), reverse=True) < now:
                    one[:], other[:] = left, right
                    improved = True
    shares = [set().union(*(chains[name] for name in share)) for share in shares]
    planned = [[step for step in steps if step["name"] in share] for share in shares]
    if {step["name"] for part in planned for step in part} != {step["name"] for step in steps}:
        raise ValueError("the plan does not contain every check")
    return planned


def dotnet(environment):
    """What actions/setup-dotnet does in the job. Without it the Velopack step fails."""
    subprocess.run(["bash", "-eo", "pipefail", "-c",
                    "command -v dotnet >/dev/null && dotnet --list-sdks | grep -q '^9[.]' || "
                    "curl --proto '=https' --tlsv1.2 -sSfL https://dot.net/v1/dotnet-install.sh |"
                    " bash -s -- --channel 9.0 --install-dir \"$HOME/.dotnet\""],
                   env=environment, check=False)
    home = f"{environment['HOME']}/.dotnet"
    if Path(home, "dotnet").exists():
        environment["DOTNET_ROOT"] = home
        environment["PATH"] = f"{home}:{environment['PATH']}"


def run(part, parts, root=ROOT):
    """Run one part as the runner runs the job: every step, whatever failed before it."""
    steps = plan(checks(root), parts)[part - 1]
    with tempfile.TemporaryDirectory(prefix="okp-smokes-") as directory:
        results = Path(directory, "ci-checks/results.tsv")
        path = Path(directory, "path")
        path.touch()
        environment = {**os.environ, "RUNNER_TEMP": directory, "GITHUB_PATH": str(path)}
        # The smokes look for the player in rust/target, where it is in the job's container.
        environment.pop("CARGO_TARGET_DIR", None)
        lines = []
        for step in steps:
            print(f"==> {step['name']}", flush=True)
            if step["provides"] == "velopack":
                dotnet(environment)
            before = len(results.read_text().splitlines()) if results.exists() else 0
            code = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]],
                                  cwd=Path(root, step["directory"]), stdin=subprocess.DEVNULL,
                                  env={**environment, **step["env"]}).returncode
            # What a step adds to GITHUB_PATH goes in front of PATH for the steps after it.
            for entry in path.read_text().splitlines():
                environment["PATH"] = f"{entry}:{environment['PATH']}"
            path.write_text("")
            recorded = results.read_text().splitlines()[before:] if results.exists() else []
            words = recorded[-1].split("\t") if recorded else ["failed", "0"]
            result = "failed" if code else words[0]
            lines.append(result)
            print(f"okp-smoke: {result}\t{words[1]}\t{step['name']}", flush=True)
        subprocess.run(["bash", Path(root, "scripts/ci-check.sh"), "--report"], env=environment,
                       check=False)
    return 0 if all(result == "passed" for result in lines) else 1


def main():
    if sys.argv[1:2] == ["plan"] and len(sys.argv) == 3:
        for number, steps in enumerate(plan(checks(), int(sys.argv[2])), 1):
            print(f"part {number}: {cost([step['name'] for step in steps])} s")
            for step in steps:
                print(f"  {SECONDS.get(step['name'], DEFAULT):4} s  {step['name']}")
        return 0
    if sys.argv[1:2] == ["run"] and len(sys.argv) == 4:
        return run(int(sys.argv[2]), int(sys.argv[3]))
    print(__doc__, file=sys.stderr)
    return 64


if __name__ == "__main__":
    sys.exit(main())
