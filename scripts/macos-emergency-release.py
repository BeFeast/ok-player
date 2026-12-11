#!/usr/bin/env python3
"""Coordinate the existing signed M4 Beta build through a configured M4 runner."""

import argparse
import datetime as dt
import plistlib
import re
import shlex
import subprocess
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
SHA = re.compile(r"[0-9a-f]{40}")
BUILD = re.compile(r"[0-9]+(?:\.[0-9]+)*")


def installed(source, app, target):
    with (app / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    if info.get("OKPSourceSHA") != source or not BUILD.fullmatch(str(info.get("CFBundleVersion", ""))):
        raise ValueError("the requested source is not installed")
    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True)
    return f"INSTALLED: ok-player {source} {info['CFBundleVersion']} {target} {dt.datetime.now(dt.timezone.utc).isoformat()}"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("run", "stage", "verify"))
    parser.add_argument("--source", required=True)
    parser.add_argument("--runner", help="configured executable that runs a stage or verify phase on the M4")
    parser.add_argument("--app", type=Path, default=Path.home() / "Applications/OK Player.app")
    parser.add_argument("--target", default="M4")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    if not SHA.fullmatch(args.source) or not re.fullmatch(r"[a-zA-Z0-9_.-]+", args.target):
        parser.error("expected a full lowercase source SHA and a target name")
    release = [sys.executable, "-I", str(SCRIPTS / "macos-local-release.py")]
    source = ["--source", args.source]
    if args.phase == "stage":
        commands = [release + ["build", *source, "--stage"]]
    elif args.phase == "verify":
        if args.dry_run:
            print(f"DRY RUN: verify the installed {args.app} signature and source {args.source}")
            return 0
        print(installed(args.source, args.app, args.target))
        return 0
    else:
        if not args.runner:
            parser.error("--runner is required on the release coordinator")
        commands = [[args.runner, "stage", *source], release + ["publish", *source, "--keep-staging"],
                    [args.runner, "verify", *source, "--target", args.target]]
    if args.dry_run:
        for command in commands:
            print("DRY RUN: " + shlex.join(command))
        return 0
    for command in commands[:-1]:
        subprocess.run(command, check=True, stdout=sys.stderr)
    response = subprocess.run(commands[-1], check=True, capture_output=True, text=True).stdout
    if args.phase == "stage":
        print(response, end="")
    else:
        pattern = re.compile(rf"INSTALLED: ok-player {args.source} [0-9][0-9.]* {re.escape(args.target)} \S+")
        receipt = next((line for line in response.splitlines() if pattern.fullmatch(line)), None)
        if not receipt:
            raise ValueError("M4 runner did not confirm installation of the requested source")
        print(receipt)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (subprocess.SubprocessError, OSError, ValueError, plistlib.InvalidFileException) as error:
        sys.exit("ok-player emergency release: " + str(error))
