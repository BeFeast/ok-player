#!/usr/bin/env python3
"""Run SkipIntroTests with a synthetic film. After tvos/build.sh simulator:
python3 tvos/UITests/verify-intro.py DEVICE [XCODEBUILD ARGUMENT ...]
"""
from datetime import datetime, timezone
from http.server import ThreadingHTTPServer
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.parse import urlsplit

TVOS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("remote", TVOS / "verify-remote.py")
remote = importlib.util.module_from_spec(spec)
spec.loader.exec_module(remote)
remote.SECONDS = 120


class Jellyfin(remote.Jellyfin):
    def do_GET(self):
        path = urlsplit(self.path).path
        server = self.server
        if path.startswith("/__case/"):
            server.case = path.split("/")[-1]
            server.events = []
            server.sent_video = False
            film = remote.fake.movie(remote.SECONDS)
            film["ParentId"] = remote.fake.hover.STORAGE
            film["UserData"].update(PlaybackPositionTicks=600_000_000 if server.case in ("resume", "episode") else 0,
                                    LastPlayedDate=datetime.now(timezone.utc).isoformat())
            server.fixture = (film, {}, b"", b"")
            return self.reply({})
        if path.startswith("/__sample/"):
            event, second = path.split("/")[-2:]
            server.events.append([event, second])
            return self.reply({})
        if path == "/__events":
            return self.reply(server.events.copy())
        if path == "/UserItems/Resume":
            if server.case == "resume" and remote.fake.hover.FOLDER in self.path.replace("-", ""):
                return self.rows(server.fixture[0])
            return self.rows()
        if path == "/Items" and "sortBy=" in self.path and "parentId=" not in self.path and "ids=" not in self.path:
            return self.rows(server.fixture[0])
        if path == f"/MediaSegments/{remote.MOVIE}":
            server.events.append(["marks" if server.sent_video else "early", "0"])
            if server.case == "error":
                return self.reply({}, status=500)
            marks = [{"Type": "Intro", "StartTicks": 80_000_000 if server.case == "middle" else 0,
                      "EndTicks": 243_750_000}]
            return self.reply({"Items": [] if server.case == "empty" else marks})
        if "/hls1/main/" in path and not server.sent_video:
            if server.case == "resume":
                # Leave time for a premature lookup before the first frame can arrive.
                time.sleep(1)
            server.sent_video = True
        super().do_GET()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.film, server.text_delay = remote.Server("ffmpeg", Path(folder), "h264", 0), 0
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            return subprocess.call([
                "xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
                "-destination", f"id={sys.argv[1]}", "-only-testing:OKPlayerTVUITests/SkipIntroTests",
                "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_INTRO_TEST",
                "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=TVOS,
                env=dict(os.environ, TEST_RUNNER_OKP_INTRO_PORT=str(server.server_port)))
        finally:
            server.film.stop()
            server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
