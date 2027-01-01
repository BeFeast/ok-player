#!/usr/bin/env python3
"""Run EndFocusTests in a tvOS Simulator: a film plays to its end, and Home has to have the focus (#1983).

Usage: verify-end.py DEVICE [XCODEBUILD ARGUMENT ...]

DEVICE is the id of a Simulator from `xcrun simctl list devices tvOS`. Run
`tvos/build.sh simulator` once before, for the static library and the Xcode project. Other
arguments go to xcodebuild, like `-derivedDataPath .build-xcode`. No window opens. It needs ffmpeg.

"Last Local" lasts a minute and is open at second 50. The tests choose by /__case/NAME what the
server lists once it has been played:
  stays    Continue Watching still has it, in the second place
  leaves   Continue Watching has the two other films
  empties  Continue Watching is empty, and only Recently Added is there
In leavesslow, Continue Watching takes four seconds and Fourth Film is always in Recently Added.
"""
from datetime import datetime, timezone
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.parse import parse_qs, urlsplit
import uuid

TVOS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("remote", TVOS / "verify-remote.py")
remote = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote)
remote.SECONDS = 60


def film(number, name, position):
    row = dict(remote.fake.movie(remote.SECONDS), ParentId=remote.fake.hover.STORAGE, Name=name)
    if number:
        row["Id"] = uuid.UUID(int=number).hex
    row["UserData"] = {"ItemId": row["Id"], "PlaybackPositionTicks": position * 10_000_000, "Played": False}
    return row


LAST, NEXT, THIRD = film(0, "Last Local", 50), film(101, "Next Film", 20), film(102, "Third Film", 10)
FOURTH = film(103, "Fourth Film", 0)


class Jellyfin(remote.Jellyfin):
    case, played = "leaves", False

    def log_message(self, *_):
        pass

    def do_GET(self):
        uri = urlsplit(self.path)
        params = {key: values[0] for key, values in parse_qs(uri.query).items()}
        path = uri.path.replace("-", "").lower()
        if path.startswith("/__case/"):
            Jellyfin.case, Jellyfin.played = path.rsplit("/", 1)[1], False
            # The app keeps its own place of a film. A newer date on the server wins over that.
            LAST["UserData"]["LastPlayedDate"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.0000000Z")
            return self.reply({})
        if path.endswith("/main.m3u8"):
            Jellyfin.played = True
        if path.endswith("/ancestors"):
            return self.reply([{"Name": "Movies", "Id": remote.fake.hover.FOLDER, "Type": "CollectionFolder",
                                "CollectionType": "movies"}])
        if uri.path == "/UserItems/Resume":
            if params.get("parentId", "").replace("-", "") not in ("", remote.fake.hover.FOLDER):
                return self.rows()
            if not Jellyfin.played:
                return self.rows(LAST, NEXT, THIRD)
            if Jellyfin.case.endswith("slow"):
                time.sleep(4)
            if Jellyfin.case.startswith("stays"):
                return self.rows(NEXT, LAST)
            return self.rows(*([] if Jellyfin.case.startswith("empties") else [NEXT, THIRD]))
        if uri.path == "/Items" and "sortBy" in params and "parentId" not in params and "ids" not in params:
            if Jellyfin.case == "leavesslow":
                return self.rows(FOURTH, THIRD, NEXT, LAST)
            return self.rows(THIRD, NEXT, LAST)
        super().do_GET()


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.film, server.text_delay = remote.Server("ffmpeg", Path(folder), "h264", 0), 0
        server.fixture = (LAST, {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        # xcodebuild hands variables with this prefix to the tests, without it.
        env = dict(os.environ, TEST_RUNNER_OKP_END_PORT=str(server.server_port))
        result = subprocess.run(
            ["xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
             "-destination", f"id={sys.argv[1]}", "-only-testing:OKPlayerTVUITests/EndFocusTests",
             "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=TVOS, env=env)
        server.film.stop()
        server.shutdown()
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
