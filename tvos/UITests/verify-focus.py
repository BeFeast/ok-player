#!/usr/bin/env python3
"""Run ReturnFocusTests and SharingQuestionTests in a tvOS Simulator against a synthetic Jellyfin on loopback.

Usage: verify-focus.py DEVICE [XCODEBUILD ARGUMENT ...]

DEVICE is the id of a Simulator from `xcrun simctl list devices tvOS`. Run
`tvos/build.sh simulator` once before, for the static library and the Xcode project. Other
arguments go to xcodebuild, like `-derivedDataPath .build-xcode`. No window opens.

Set OKP_FOCUS_FOLDERS=unavailable to exercise individual ancestor checks after a failed scan.
Set OKP_FOCUS_GRID=1 for season and movie grids, including real playback with ffmpeg.
Set OKP_FOCUS_LONG=1 to run only the offscreen active library regression with 20 libraries.
The Shows library has 120 shows in pages of 36, each with three seasons, except:
2 is empty, 3 opens after three seconds, 4 has 72 seasons whose second page takes three
seconds, and 5 has 72 whose second page fails the first time.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
from threading import Thread
import tempfile
import time
from urllib.parse import parse_qs, urlsplit
import uuid

TVOS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("remote", TVOS / "verify-remote.py")
remote = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote)
SHOWS = remote.fake.SHOWS
GRID = os.getenv("OKP_FOCUS_GRID") == "1"
LONG = os.getenv("OKP_FOCUS_LONG") == "1"
IDS = [uuid.UUID(int=0x3F7F511162BD420ABE5B000000000000 + number).hex for number in range(1, 121)]


SEASON = uuid.UUID(int=uuid.UUID(IDS[0]).int + 0x1000).hex
EPISODES = {uuid.UUID(int=1000 + n).hex for n in range(1, 101)}
GRID_TESTS = ["One", "Nine", "Ten", "Eleven", "Twelve", "TwentyFive", "Hundred",
              "Movies", "MoviesSixty", "MoviesTwoHundred", "Details", "Return"]


def grid_rows(count, episodes):
    parent = SEASON if episodes else remote.fake.hover.STORAGE
    for n in range(1, count + 1):
        item = uuid.UUID(int=(1000 if episodes else 2000) + n).hex
        row = dict(remote.fake.movie(120), Id=item, ParentId=parent,
                   Name=f"Episode {n:03}" if episodes else f"Film {n:03}",
                   UserData={"ItemId": item, "Played": False, "PlaybackPositionTicks": 0})
        if episodes:
            row.update(Type="Episode", SeasonId=SEASON, SeriesId=IDS[0], SeriesName="Show 001",
                       ParentIndexNumber=1, IndexNumber=n)
        yield row


class Jellyfin(remote.Jellyfin):
    failed = False
    hidden = uuid.UUID(int=90).hex
    child = uuid.UUID(int=91).hex
    leaked = False

    def log_message(self, *_):
        pass

    def page(self, params, parent, name, kind, count):
        start, limit = int(params.get("startIndex", 0)), int(params["limit"])
        rows = [{"Id": uuid.UUID(int=uuid.UUID(parent).int + 0x1000 * number).hex if kind == "Season" else IDS[number - 1],
                 "ParentId": parent, "Name": f"{name} {number:03}", "Type": kind}
                for number in range(start + 1, min(start + limit, count) + 1)]
        self.reply({"Items": rows, "TotalRecordCount": count, "StartIndex": start})

    def do_GET(self):
        uri = urlsplit(self.path)
        params = {key: values[0] for key, values in parse_qs(uri.query).items()}
        parent = params.get("parentId", "").replace("-", "")
        hover = remote.fake.hover
        hidden = dict(hover.folder_row(self.hidden, "A folder", hover.STORAGE), Tags=["adult"])
        if hover.asks_for_folders(uri):
            time.sleep(0.6)
            if os.getenv("OKP_FOCUS_FOLDERS") == "unavailable":
                return self.send_error(503)
            self.reply_folders(uri, hover.folder_row(hover.STORAGE, "movies", hover.DISKS), hidden)
            return
        path = uri.path.replace("-", "").lower()
        if GRID:
            if path.startswith(("/__size/", "/__movies/")):
                count = int(path.split("/")[-1])
                if path.startswith("/__movies/"):
                    self.server.movies = count
                else:
                    self.server.size = count
                    self.server.streamed = None
                return self.reply({})
            if path.startswith("/__streamed/"):
                return self.reply({"episode": self.server.streamed})
            if path == "/items" and parent in (SEASON, hover.FOLDER) and "startIndex" in params:
                episodes = parent == SEASON
                count = self.server.size if episodes else self.server.movies
                start, limit = int(params["startIndex"]), int(params["limit"])
                rows = list(grid_rows(count, episodes))[start:start + limit]
                return self.reply({"Items": rows, "TotalRecordCount": count, "StartIndex": start})
            episode = next((part for part in path.split("/") if part in EPISODES), None)
            if episode:
                if path.endswith("/images/primary"):
                    return self.reply(self.server.cover, "image/jpeg")
                if "/images/backdrop" in path:
                    return self.reply(self.server.backdrop, "image/jpeg")
                if path.endswith("/ancestors"):
                    return self.reply([{"Id": SEASON, "Type": "Season"}, {"Id": IDS[0], "Type": "Series"},
                                       {"Id": SHOWS, "Type": "CollectionFolder", "CollectionType": "tvshows"}])
                if path.startswith("/videos/") or path.endswith("/playbackinfo") or path.endswith("/userdata"):
                    self.path = self.path.replace(str(uuid.UUID(episode)), episode).replace(episode, remote.MOVIE)
                    super().do_GET()
                    if "/hls1/main/" in path:
                        self.server.streamed = int(episode, 16) - 1000
                    return
        if self.child in path and "/ancestors" in path:
            return self.reply([hidden, {"Name": "Movies", "Id": hover.FOLDER, "Type": "CollectionFolder",
                                        "CollectionType": "movies"}])
        if self.child in path and "/images/" in path:
            Jellyfin.leaked = True
            return self.send_error(404)
        child = dict(remote.fake.movie(120), Id=self.child, Name="Hidden child", ParentId=self.hidden,
                     UserData=dict(remote.fake.movie(120)["UserData"], ItemId=self.child),
                     ImageTags={"Primary": "cover"}, BackdropImageTags=["wide"])
        if LONG and uri.path == "/UserViews":
            def library(name, ident, kind="movies"):
                return {"Name": name, "Id": ident, "Type": "CollectionFolder", "CollectionType": kind}
            extras = [library(f"Extra {n:02}", uuid.UUID(int=700 + n).hex) for n in range(18)]
            return self.rows(library("Movies", hover.FOLDER), *extras, library("Shows", SHOWS, "tvshows"))
        if uri.path == "/UserItems/Resume":
            return self.rows(child)
        if uri.path == "/Items" and (parent == hover.FOLDER or "sortBy" in params and not parent and "ids" not in params):
            return self.rows(child, self.server.fixture[0])
        if uri.path != "/Items" or "startIndex" not in params or parent not in [SHOWS, *IDS]:
            return super().do_GET()
        if parent == SHOWS:
            return self.page(params, parent, "Show", "Series", len(IDS))
        number, more = IDS.index(parent) + 1, params["startIndex"] != "0"
        if number == 3 or (number == 4 and more):
            time.sleep(3)
        if number == 5 and more and not Jellyfin.failed:
            Jellyfin.failed = True
            return self.send_error(500)
        self.page(params, parent, "Season", "Season", {2: 0, 4: 72, 5: 72}.get(number, 3))


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.film, server.fixture = None, (remote.fake.movie(120), {}, b"", b"")
        if GRID:
            server.size = 10
            server.movies = 9
            server.streamed = None
            server.text_delay = 0
            def picture(color):
                return subprocess.check_output([
                    "ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", f"color=c={color}:s=320x180",
                    "-frames:v", "1", "-c:v", "mjpeg", "-f", "image2pipe", "-",
                ], timeout=15)
            server.cover = picture("0x00ff00")
            server.backdrop = picture("0x202020")
            server.film = remote.Server("ffmpeg", Path(folder), "h264", 0)
        server.fixture[0].update(ParentId=remote.fake.hover.STORAGE,
                                 UserData={"ItemId": remote.MOVIE, "PlaybackPositionTicks": 0, "Played": False})
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        # xcodebuild hands variables with this prefix to the tests, without it.
        env = dict(os.environ, TEST_RUNNER_OKP_FOCUS_PORT=str(server.server_port))
        target = "OKPlayerTVUITests/ReturnFocusTests"
        if LONG:
            env["TEST_RUNNER_OKP_FOCUS_LONG"] = "1"
            target += "/testAViewerWhoGoesElsewhereWhileAPageLoadsKeepsTheFocus"
        targets = [f"-only-testing:{target}"]
        if not LONG:
            cases = [f"{target}/testGrid{case}" for case in GRID_TESTS]
            if GRID:
                targets = [f"-only-testing:{case}" for case in cases]
            else:
                targets.extend(f"-skip-testing:{case}" for case in cases)
                targets.append("-only-testing:OKPlayerTVUITests/SharingQuestionTests")
        result = subprocess.run(
            ["xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
             "-destination", f"id={sys.argv[1]}", *targets,
             "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=TVOS, env=env)
        server.shutdown()
        if server.film:
            server.film.stop()
    if Jellyfin.leaked:
        sys.exit("An image was requested for a child of a hidden folder")
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
