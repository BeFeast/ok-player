#!/usr/bin/env python3
"""A practice Jellyfin for an Apple TV and an iPhone Simulator at once, which keeps the place in its film.

Usage: serve-places.py [PORT]

Both apps sign in as its only user. It prints every place that an app writes, and what it has after that. A stop
follows the rules of Jellyfin 12.4: below 5 % the place is cleared, above 90 % the film is played, and the
time is that of the request. Needs ffmpeg. Ends with Control-C.
"""
from datetime import datetime, timezone
from http.server import ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("lines", HERE / "verify-lines.py")
lines = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lines)
remote = lines.remote
LENGTH = remote.SECONDS * 10_000_000


class Jellyfin(lines.Jellyfin):
    def data(self):
        return self.server.fixture[0]["UserData"]

    def is_place(self):
        path = self.path.replace("-", "").split("?")[0]
        return path == f"/UserItems/{remote.MOVIE}/UserData"

    def do_GET(self):
        if self.is_place():
            return self.reply(self.data())
        if self.path.startswith("/UserItems/Resume"):
            rows = self.server.fixture[:1] if self.data()["PlaybackPositionTicks"] else ()
            return self.reply({"Items": rows, "TotalRecordCount": len(rows)})
        super().do_GET()

    def do_POST(self):
        is_stop = self.path == "/Sessions/Playing/Stopped"
        if not is_stop and not self.is_place():
            return super().do_POST()
        sent = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        data = self.data()
        if is_stop:
            ticks = sent["PositionTicks"]
            over = ticks > LENGTH * 0.9
            kept = 0 if over or ticks < LENGTH * 0.05 else ticks
            data.update(PlaybackPositionTicks=kept, Played=over or data["Played"])
            if over or kept:
                data["LastPlayedDate"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        else:
            data.update(sent)
        place = data["PlaybackPositionTicks"] / 10_000_000
        print(f"{'stop ' if is_stop else 'place'} {json.dumps(sent)}\n  -> {place:.1f} s, played {data['Played']}, "
              f"date {data['LastPlayedDate']}", flush=True)
        if is_stop:
            return self.reply(b"", status=204)
        self.reply(data)


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", port), Jellyfin) as server:
        server.film, server.text_delay = lines.Film("ffmpeg", Path(folder), "h264", 0), 0
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        movie = remote.fake.movie(remote.SECONDS)
        movie["UserData"] = {"ItemId": remote.MOVIE, "PlaybackPositionTicks": 0, "Played": False, "PlayCount": 0,
                             "IsFavorite": False, "LastPlayedDate": None}
        server.fixture = (movie, {}, b"", b"")
        print(f"http://127.0.0.1:{server.server_port}", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.film.stop()


if __name__ == "__main__":
    main()
