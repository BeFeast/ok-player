#!/usr/bin/env python3
"""Serve the synthetic Jellyfin of scripts/verify-jellyfin-hover.py on loopback for an XCTest.

Usage: serve-fake-jellyfin.py MEDIA SECONDS [DELAY]

It needs no ffmpeg: MEDIA is served as the movie's file. Prints the port, then serves
until its standard input closes, so it never outlives the test that started it. With DELAY it
takes so many seconds to say which files a film has, as a server far away does.
"""
from hashlib import md5
import importlib.util
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import sys
from threading import Thread
from time import sleep
from urllib.parse import parse_qs, urlsplit

SPEC = importlib.util.spec_from_file_location("hover", Path(__file__).resolve().parents[1] / "verify-jellyfin-hover.py")
hover = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hover)
RESUME_TICKS = 300_000_000
SHOWS = "2f7f511162bd420abe5bf5d3d76b28fb"
SHOW = "3f7f511162bd420abe5bf5d3d76b28fb"
SEASON = "4f7f511162bd420abe5bf5d3d76b28fb"
EPISODE = "5f7f511162bd420abe5bf5d3d76b28fb"
NEXT = "6f7f511162bd420abe5bf5d3d76b28fb"
SHOW_LIBRARY = {"Name": "Shows", "Id": SHOWS, "Type": "CollectionFolder", "CollectionType": "tvshows"}
SERIES = {"Id": SHOW, "ParentId": SHOWS, "Name": "Midnight Line", "Type": "Series"}
SEASON_ROW = {"Id": SEASON, "ParentId": SHOW, "Name": "Season 1", "Type": "Season"}


class Fixture(hover.Fixture):
    """The parent's movies, with a resume point for the playable one, and one show with one
    episode, which is followed by another. They play the same file."""

    def folders(self):
        return (*super().folders(), SHOW_LIBRARY, SERIES, SEASON_ROW)

    def rows(self, *rows):
        self.reply({"Items": list(rows), "TotalRecordCount": len(rows)})

    def do_POST(self):
        """Every name is an account of its own, as on a real server."""
        if self.path != "/Users/AuthenticateByName":
            super().do_POST()
            return
        name = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["Username"]
        self.reply({"User": {"Name": name, "Id": md5(name.encode()).hexdigest()}, "AccessToken": "fixture",
                    "ServerId": md5(b"server").hexdigest()})

    def do_GET(self):
        uri = urlsplit(self.path)
        params = {key: values[0] for key, values in parse_qs(uri.query).items()}
        parent = params.get("parentId", "").replace("-", "")
        term = params.get("searchTerm")
        if uri.path == f"/UserItems/{hover.MOVIE}/UserData":
            self.reply(self.server.fixture[0]["UserData"])
        elif uri.path == "/UserViews":
            self.rows(hover.MOVIE_LIBRARY, SHOW_LIBRARY)
        elif uri.path in {f"/Items/{EPISODE}/Ancestors", f"/Items/{NEXT}/Ancestors"}:
            self.reply([SEASON_ROW, SERIES, SHOW_LIBRARY])
        elif uri.path == f"/Items/{SHOW}/Ancestors":
            self.reply([SHOW_LIBRARY])
        elif uri.path == "/Items" and "ids" in params and params.get("enableImages") == "false":
            self.folder_batch(params["ids"])
        elif uri.path == "/Items" and parent == SHOW:
            self.rows(SEASON_ROW)
        elif uri.path == "/Items" and "ids" in params and "MediaSources" in params.get("fields", ""):
            # A saved playlist asks which files a film has before it opens one of them.
            film = self.server.fixture[0]
            known = {hover.MOVIE: film, EPISODE: episode(film), NEXT: following(film)}
            self.rows(*[dict(known[item], MediaSources=[
                {"Id": hover.EDITION, "Protocol": "File", "Type": "Default", "Container": "mp4", "SupportsDirectPlay": True,
                 "MediaStreams": [{"Type": "Video", "Codec": "h264", "Height": 720, "Index": 0}]}])
                for item in params["ids"].replace("-", "").split(",") if item in known])
        elif uri.path == "/Items" and (parent == SEASON or params.get("ids", "").replace("-", "") == EPISODE):
            self.rows(episode(self.server.fixture[0]))
        elif uri.path == f"/Items/{EPISODE}":
            self.reply(episode(self.server.fixture[0]))
        elif uri.path == f"/UserItems/{EPISODE}/UserData":
            self.reply(episode(self.server.fixture[0])["UserData"])
        elif uri.path == f"/Shows/{SHOW}/Episodes":
            self.rows(episode(self.server.fixture[0]), following(self.server.fixture[0]))
        elif uri.path == "/Items" and params.get("ids", "").replace("-", "") == NEXT:
            self.rows(following(self.server.fixture[0]))
        elif uri.path == f"/Items/{NEXT}":
            self.reply(following(self.server.fixture[0]))
        elif uri.path == f"/UserItems/{NEXT}/UserData":
            self.reply(following(self.server.fixture[0])["UserData"])
        elif uri.path == "/Items" and parent == SHOWS:
            found = term is None or term.lower() in "midnight line"
            self.rows(*[SERIES] * found)
        elif uri.path == "/Items" and term is not None and term.lower() not in "last local":
            self.rows()
        else:
            if uri.path.endswith("/PlaybackInfo"):
                sleep(self.server.delay)
            self.path = self.path.replace(EPISODE, hover.MOVIE).replace(NEXT, hover.MOVIE)
            super().do_GET()


def episode(film):
    return dict(film, Id=EPISODE, Name="The Signal", Type="Episode", ParentId=SEASON, SeasonId=SEASON, SeriesId=SHOW,
                SeriesName="Midnight Line", ParentIndexNumber=1, IndexNumber=2,
                UserData=dict(film["UserData"], ItemId=EPISODE))


def following(film):
    return dict(episode(film), Id=NEXT, Name="The Answer", IndexNumber=3,
                UserData={"ItemId": NEXT, "Played": False, "PlayCount": 0, "PlaybackPositionTicks": 0})


def movie(seconds):
    return {
        "Id": hover.MOVIE, "ParentId": hover.FOLDER, "Name": "Last Local", "Type": "Movie", "MediaType": "Video", "ProductionYear": 2025,
        "RunTimeTicks": int(seconds * 10_000_000), "MediaSourceCount": 1,
        "UserData": {"ItemId": hover.MOVIE, "Played": False, "PlayCount": 1,
                     "LastPlayedDate": "2026-01-01T00:00:00Z", "PlaybackPositionTicks": RESUME_TICKS},
    }


def main(media, seconds, delay="0"):
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.fixture = (movie(float(seconds)), {}, b"", b"")
        server.video = Path(media)
        server.sheets = 0
        server.delay = float(delay)
        server.subtitle_requests = []
        Thread(target=server.serve_forever, daemon=True).start()
        print(server.server_port, flush=True)
        sys.stdin.read()
        server.shutdown()


if __name__ == "__main__":
    main(*sys.argv[1:])
