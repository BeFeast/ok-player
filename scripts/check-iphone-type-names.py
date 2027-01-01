#!/usr/bin/env python3
"""Find a type of the iPhone app that hides one of the same name in RemoteKit.

The app compiles its own files, some of the Apple TV app and one of the Mac. Inside it their types
win over those of RemoteKit without a word, so the app does not compile or takes the wrong type.
`swift test` builds RemoteKit alone and stays green, and CI does not build the app.

Only types at the top of a file count, those that start a line. In RemoteKit only the public ones do,
because the app sees no others. In the app a private one counts too: it hides the name in its file.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

MODIFIER = r"(?:public|open|internal|package|fileprivate|private|final|indirect|nonisolated|distributed)"
TYPE = re.compile(
    rf"^(?P<before>(?:@\w+(?:\([^)\n]*\))?[ \t]+|{MODIFIER}[ \t]+)*)"
    r"(?:class|struct|enum|protocol|actor|typealias)[ \t]+(?P<name>\w+)", re.MULTILINE)
# One that starts a line. Elsewhere it can be a text, as in "image/*".
COMMENT = re.compile(r"^[ \t]*/\*.*?\*/", re.DOTALL | re.MULTILINE)


def types(file: Path, only_public: bool) -> dict[str, str]:
    """Every name with the place where it is."""
    # A comment gives way to its line breaks, so the lines keep their numbers.
    text = COMMENT.sub(lambda found: "\n" * found[0].count("\n"), file.read_text(encoding="utf-8"))
    return {found["name"]: f"{file}:{text.count(chr(10), 0, found.start()) + 1}"
            for found in TYPE.finditer(text)
            if not only_public or re.search(r"\b(?:public|open)\b", found["before"])}


def app_sources(project: Path) -> list[str]:
    """The `sources` of the app in project.yml. Python on a Mac has no YAML."""
    sources, target, inside = [], False, False
    for line in project.read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        indent = len(line) - len(line.lstrip())
        if indent <= 2:
            target, inside = line.rstrip() == "  OKPlayerRemote:", False
        elif target and indent == 4:
            inside = line.strip() == "sources:"
        elif inside and (entry := re.match(r"\s+- (?:path: )?[\"']?([^\"'#]+?)[\"']?\s*$", line)):
            sources.append(entry[1])
    return sources


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    ios = parser.parse_args().root / "ios"

    files = []
    for source in app_sources(ios / "project.yml"):
        path = ios / source
        if path.is_dir():
            files += sorted(path.rglob("*.swift"))
        elif path.is_file():
            files.append(path)
        elif not source.startswith("Generated/"):
            print(f"ERROR: ios/project.yml names {source}, which is not there.")
            return 2
    library = {name: place for file in sorted((ios / "RemoteKit").rglob("*.swift"))
               for name, place in types(file, only_public=True).items()}
    # Without this a moved folder would turn the check green for good.
    if not files or not library:
        print("ERROR: no Swift files of the app, or no public types in RemoteKit.")
        return 2

    clashes = [(name, place, library[name]) for file in files
               for name, place in types(file, only_public=False).items() if name in library]
    for name, place, other in clashes:
        print(f"{place}: {name} hides the one of RemoteKit at {other}. Rename one of them.")
    if clashes:
        return 1
    print(f"OK: none of {len(library)} public types of RemoteKit is hidden in {len(files)} files of the iPhone app.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
