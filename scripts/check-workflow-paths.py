#!/usr/bin/env python3
"""Check push and pull_request filters against the scripts reached by run steps.

Follow static shell calls, including the root and script-directory idioms in
this tree. Never execute workflow text or evaluate shell substitutions.
"""
import argparse
from collections import deque
from fnmatch import fnmatchcase
from functools import lru_cache
from pathlib import Path
import re
import shlex
import sys

import yaml


def matches(path, pattern):
    """Actions '*' stays in a path segment, while '**' may span directories."""
    parts = path.split("/")
    pats = pattern.split("/")

    @lru_cache(None)
    def walk(i, j):
        if j == len(pats):
            return i == len(parts)
        if pats[j] == "**":
            return walk(i, j + 1) or (i < len(parts) and walk(i + 1, j))
        return i < len(parts) and fnmatchcase(parts[i], pats[j]) and walk(i + 1, j + 1)

    return walk(0, 0)


def covered(path, patterns):
    included = False
    for pattern in patterns:
        negative = pattern.startswith("!")
        if matches(path, pattern[1:] if negative else pattern):
            included = not negative
    return included


# source "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/helper.sh"
HERE = re.compile(r'\$\(dirname\s+(?:--\s+)?["\x27]?(?:\$0|\$\{BASH_SOURCE\[0\]\})["\x27]?\)')
CD_PWD = re.compile(r'\$\(cd\s+(?:--\s+)?["\x27]?([\w./-]+)["\x27]?\s*&&\s*pwd\s*\)')
VAR = re.compile(r'\$(?:\{(\w+)\}|(\w+))')
INTERPRETERS = {"bash", "sh", "source", ".", "python", "python3", "node", "pwsh", "exec"}


def calls(script, directory):
    variables = {}
    for line in script.replace("\\\n", " ").splitlines():
        line = CD_PWD.sub(r"\1", HERE.sub(directory, line.strip()))
        if not line or line.startswith("#"):
            continue
        tokens = shlex.shlex(line, posix=True, punctuation_chars=";&|")
        tokens.whitespace_split = True
        try:
            words = list(tokens)
        except ValueError:  # e.g. a line within a multi-line string
            continue
        command = True
        for word in words:
            if word and not word.strip(";&|"):
                command = True
                continue
            if not command:
                continue
            word = VAR.sub(lambda m: variables.get(m[1] or m[2], m[0]), word)
            if re.match(r"^\w+=", word):
                name, value = word.split("=", 1)
                variables[name] = value
                continue
            if (word in INTERPRETERS or word.startswith("-")
                    or word in ("if", "then", "else", "do", "!", "env", "local", "export")):
                continue
            command = False
            # A caller may spell a path as "$ROOT/scripts/..." or "$root/scripts/...".
            yield re.sub(r"^\$\{?\w+\}?/(?=scripts/)", "", word)


def dependencies(root, workflow):
    pending = deque()
    default = workflow.get("defaults", {}).get("run", {}).get("working-directory", ".")
    for job in workflow["jobs"].values():
        job_dir = job.get("defaults", {}).get("run", {}).get("working-directory", default)
        for step in job.get("steps", []):
            cwd = (root / step.get("working-directory", job_dir)).resolve()
            if cwd.is_relative_to(root):
                pending.extend((name, cwd, ()) for name in calls(step.get("run", ""), "."))
    seen = set()
    while pending:
        name, cwd, chain = pending.popleft()
        candidate = (cwd / name).resolve()
        if not candidate.is_relative_to(root) or not candidate.is_file():
            continue
        path = candidate.relative_to(root).as_posix()
        if (path, cwd) in seen:
            continue
        seen.add((path, cwd))
        route = (*chain, path)
        yield path, route
        if candidate.suffix in ("", ".sh", ".bash", ".ps1", ".psm1"):
            pending.extend((child, cwd, route) for child in calls(candidate.read_text(), str(candidate.parent)))


def violations(root):
    for provider in (".github", ".forgejo"):
        for file in sorted((root / provider / "workflows").glob("*.y*ml")):
            if file.suffix not in (".yml", ".yaml"):
                continue
            workflow = yaml.load(file.read_text(), Loader=yaml.BaseLoader)
            events = workflow.get("on")
            if not isinstance(events, dict):
                continue
            for event in ("pull_request", "push"):
                config = events.get(event) or {}
                if "paths" not in config and "paths-ignore" not in config:
                    continue
                key = "paths" if "paths" in config else "paths-ignore"
                for path, route in dependencies(root, workflow):
                    if covered(path, config[key]) != (key == "paths"):
                        yield (f"{file.relative_to(root)} {event}.{key} misses {path}"
                               f" (via {' -> '.join(route)})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    errors = list(violations(parser.parse_args().root.resolve()))
    for error in errors:
        print(error, file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
