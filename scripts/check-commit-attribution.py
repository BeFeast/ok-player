#!/usr/bin/env python3
"""Refuse a pull request that has a commit signed by an AI tool, or one that would close an issue.

Reads the message of every commit that HEAD has and main does not. Commits on main
stay as they are: some are signed, and published history is not rewritten.

A signature is a `Co-authored-by` line that names an AI tool, or a line that says the
change was generated with one. Claude is also a person's name, so `Claude Dupont` passes
while `Claude`, `Claude Code` and `Claude Opus 5` do not; an address of the vendor is a
signature whatever the name. Plain text that mentions a tool is not one.

The forge closes an issue also for a commit that says `Closes #12` once it is on main; see
closing_words.py.
"""
import argparse
import re
import subprocess
import sys

from closing_words import closing_words

CO_AUTHOR = re.compile(r"^\s*co-authored-by\s*:\s*(?P<name>[^<]*)(?:<(?P<email>[^>]*)>?)?", re.I)
VENDOR_EMAIL = re.compile(r"[@.](?:anthropic|openai)\.com\s*$", re.I)
# These are nobody's name. Claude and Gemini may be: alone, or before a product word, a
# version or a bracket, they are the tool.
TOOL_NAME = re.compile(
    r"\b(?:anthropic|openai|chatgpt|codex)\b"
    r"|^\W*(?:google\s+)?(?:claude|gemini)"
    r"(?:\W*$|[\s-]*[\d(\[]|[\s-]+(?:code|opus|sonnet|haiku|fable|ai|cli|bot|agent|assistant"
    r"|pro|flash|ultra)\b)",
    re.I,
)
GENERATED = re.compile(
    r"^[\W_]*(?:co-)?generated\s+(?:with|by|using)\b.*\b(?:claude|anthropic|codex|openai|chatgpt|gemini)\b",
    re.I,
)


def signature(message: str) -> str | None:
    """The first line of `message` that is an AI signature."""
    for line in message.splitlines():
        author = CO_AUTHOR.match(line)
        if author and (TOOL_NAME.search(author["name"].strip())
                       or VENDOR_EMAIL.search(author["email"] or "")):
            return line.strip()
        if GENERATED.match(line):
            return line.strip()
    return None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--base", default="origin/main", help="Commits it has are not read.")
    args = parser.parse_args()

    # A base that is not there ends the check with git's error, not with a pass.
    log = subprocess.run(
        ["git", "-C", args.root, "log", "-z", "--format=%h%n%s%n%B", f"{args.base}..HEAD", "--"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace").stdout
    commits = [entry.split("\n", 2) for entry in log.split("\0") if entry]
    signed = closing = 0
    for commit, subject, message in commits:
        for words in closing_words(message):
            closing += 1
            print(f"::error title=Commit would close an issue::{commit} {subject}: {words}")
            print(f"FAIL {commit} {subject}\n     {words}", file=sys.stderr)
        line = signature(message)
        if line:
            signed += 1
            print(f"::error title=Commit signed by an AI tool::{commit} {subject}: {line}")
            print(f"FAIL {commit} {subject}\n     {line}", file=sys.stderr)
    if signed:
        print(f"FAILED: {signed} of {len(commits)} commits carry an AI signature. Make a new "
              "branch from main with the same changes and messages without these lines, and "
              "open the pull request from it. Do not force-push this one.", file=sys.stderr)
    if closing:
        print(f"FAILED: the commits would close an issue in {closing} places when they reach main. "
              "Say `Refs #N`: an issue stays open until the fix was tried in a build. Make a new "
              "branch from main with the same changes and corrected messages, and open the pull "
              "request from it. Do not force-push this one.", file=sys.stderr)
    if signed or closing:
        return 1
    print(f"OK: none of {len(commits)} commits carries an AI signature or closes an issue.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
