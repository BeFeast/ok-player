#!/usr/bin/env python3
"""Write the Continue-watching fixture the shelf-layout smoke renders (#702).

The point of the fixture is the content the shelf used to be sized by, so the rows are
chosen to be hostile: a very long title carrying emoji and hashtags, a short title, a deep
path with a long file name, and one item deliberately left without a poster. Home shows the
newest row as its hero card, so a plain newest row sits in front of them and the four
hostile rows all land in the card grid below it. Two finished rows fill "Recently played",
the section the cards must not cover (#1624).

Everything lands under one directory: `media/` holds the (empty) files history rows must
point at to be listable, `posters/` holds poster frames keyed by file stem for
`OKP_POSTER_FIXTURE_DIR`, and `state/ok-player/history.json` is the history document to
point `XDG_STATE_HOME` at.
"""

import json
import os
import subprocess
import sys
import time

LONG_TITLE = (
    "\U0001f3ac The Absolutely Enormous Director's Cut of a Film Whose Title Refuses "
    "to End \U0001f37f #restored #4k #fanedit #directorscut — Part One"
)

LONG_RELATIVE_PATH = os.path.join(
    "Documentaries",
    "Season 04 - Remastered Edition",
    "Extras and behind the scenes footage",
    "Disc 2 of 3 - director commentary track",
    "a-very-long-file-name-that-nobody-would-ever-type-by-hand-episode-11.mkv",
)


def write_poster(path):
    subprocess.run(
        [
            "ffmpeg", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc=size=320x180:rate=1:duration=1",
            "-frames:v", "1", path,
        ],
        check=True,
    )


def main():
    if len(sys.argv) != 2:
        print("usage: make-linux-recents-fixture.py <directory>", file=sys.stderr)
        return 2

    root = sys.argv[1]
    media = os.path.join(root, "media")
    posters = os.path.join(root, "posters")
    state = os.path.join(root, "state", "ok-player")
    for directory in (media, posters, state):
        os.makedirs(directory, exist_ok=True)

    now = int(time.time())
    # (relative path, title, poster wanted, seconds since it was last opened, finished)
    rows = [
        ("hero.mkv", "Hero", True, 5, False),
        ("long-title.mkv", LONG_TITLE, True, 10, False),
        ("short.mkv", "Short", True, 20, False),
        (LONG_RELATIVE_PATH, None, False, 30, False),
        ("overflow.mkv", "Oldest item on the shelf", True, 900, False),
        ("watched-1.mkv", "Watched one", False, 1000, True),
        ("watched-2.mkv", "Watched two", False, 1100, True),
    ]

    files = {}
    for relative, title, wants_poster, age, finished in rows:
        path = os.path.join(media, relative)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        # An empty file is enough: the shell lists a history row when its path is a file,
        # and an empty one also guarantees no poster can be derived from it.
        open(path, "wb").close()
        entry = {
            "position": 0.0 if finished else 900.0,
            "duration": 5400.0,
            "finished": finished,
            "updated_at_unix": now - age,
        }
        if title is not None:
            entry["title"] = title
        files[path] = entry
        if wants_poster:
            stem = os.path.splitext(os.path.basename(path))[0]
            write_poster(os.path.join(posters, f"{stem}.jpg"))

    with open(os.path.join(state, "history.json"), "w", encoding="utf-8") as handle:
        json.dump({"version": 2, "files": files}, handle, indent=2)
    return 0


if __name__ == "__main__":
    sys.exit(main())
