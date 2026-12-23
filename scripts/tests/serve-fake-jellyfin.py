#!/usr/bin/env python3
"""Serve the synthetic Jellyfin of scripts/verify-jellyfin-hover.py on loopback for an XCTest.

Usage: serve-fake-jellyfin.py MEDIA SECONDS

It needs no ffmpeg: MEDIA is served as the movie's file. Prints the port, then serves
until its standard input closes, so it never outlives the test that started it.
"""
import importlib.util
from http.server import ThreadingHTTPServer
from pathlib import Path
import sys
from threading import Thread

SPEC = importlib.util.spec_from_file_location("hover", Path(__file__).resolve().parents[1] / "verify-jellyfin-hover.py")
hover = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hover)
RESUME_TICKS = 300_000_000


class Fixture(hover.Fixture):
    """The movie list of the parent has no resume point: give the playable movie one."""

    def do_GET(self):
        if self.path == f"/UserItems/{hover.MOVIE}/UserData":
            self.reply(self.server.fixture[0]["UserData"])
        else:
            super().do_GET()


def main(media, seconds):
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        movie = {
            "Id": hover.MOVIE, "Name": "Last Local", "Type": "Movie", "MediaType": "Video", "ProductionYear": 2025,
            "RunTimeTicks": int(float(seconds) * 10_000_000), "MediaSourceCount": 1,
            "UserData": {"ItemId": hover.MOVIE, "Played": False, "PlayCount": 1,
                         "LastPlayedDate": "2026-01-01T00:00:00Z", "PlaybackPositionTicks": RESUME_TICKS},
        }
        server.fixture = (movie, {}, b"", b"")
        server.video = Path(media)
        server.sheets = 0
        server.subtitle_requests = []
        Thread(target=server.serve_forever, daemon=True).start()
        print(server.server_port, flush=True)
        sys.stdin.read()
        server.shutdown()


if __name__ == "__main__":
    main(*sys.argv[1:])
