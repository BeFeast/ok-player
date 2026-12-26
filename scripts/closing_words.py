"""What makes the forge close an issue when a change reaches main.

Forgejo and GitHub read the same words, in the text of a pull request and in the message of
every commit: `Closes #12`, `fixed owner/repo#12`, `Resolves: https://host/owner/repo/issues/12`.
Here an issue stays open until the one who needs the fix has tried it in a build, so a merge
must not close it. `Refs #12` links the two and closes nothing.
"""
import re

CLOSING = re.compile(
    r"\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)(?::\s*|\s+)"
    r"(?:(?:[\w.-]+/[\w.-]+)?[#!]\d+|https?://\S+/(?:issues|pulls?)/\d+)\b",
    re.I,
)
CODE_SPAN = re.compile(r"(`+)(?!`).+?(?<!`)\1(?!`)", re.S)


def closing_words(text: str) -> list[str]:
    """Every place in `text` that would close an issue. Quoted code closes nothing."""
    return [" ".join(found.group().split()) for found in CLOSING.finditer(CODE_SPAN.sub(" ", text))]
