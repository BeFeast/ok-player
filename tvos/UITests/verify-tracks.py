#!/usr/bin/env python3
"""Run TrackMenuTests in a tvOS Simulator against a synthetic Jellyfin with a black, silent film.

Usage: verify-tracks.py DEVICE [XCODEBUILD ARGUMENT ...]

The same preparation as verify-lines.py. The film has two sounds, and English
subtitles twice: full and for the hard of hearing. The Siri Remote's buttons choose from both lists, and the server says
which sound the app asked for. The pictures of both lists are kept in the test result.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("lines", HERE / "verify-lines.py")
lines = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lines)
remote = lines.remote


class Film(lines.Film):
    def make(self):
        remote.run(self.ffmpeg, "-f", "lavfi", "-i", "color=c=black:s=1920x1080:r=24", "-f", "lavfi", "-i",
                   "anullsrc=r=48000:cl=stereo", "-map", "0:v", "-map", "1:a", "-map", "1:a", "-t", remote.SECONDS,
                   "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "48", "-keyint_min", "48",
                   "-sc_threshold", "0", "-c:a", "ac3", self.source)

    def streams(self):
        text = {"Type": "Subtitle", "Codec": "subrip", "IsTextSubtitleStream": True}
        sound = {"Type": "Audio", "Codec": "ac3", "Channels": 2}
        return [super().streams()[0], dict(sound, Index=1, Language="eng"),
                dict(text, Index=2, Language="eng"), dict(text, Index=3, Language="eng", IsHearingImpaired=True),
                dict(sound, Index=4, Language="heb", Title="Commentary")]


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), lines.Jellyfin) as server:
        server.film, server.text_delay = Film("ffmpeg", Path(folder), "h264", 0), 0
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ, TEST_RUNNER_OKP_TRACKS_PORT=str(server.server_port))
        result = subprocess.run(
            ["xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
             "-destination", f"id={sys.argv[1]}", "-only-testing:OKPlayerTVUITests/TrackMenuTests",
             "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=HERE.parent, env=env)
        sounds = server.film.sounds
        server.film.stop()
        server.shutdown()
    if sounds != [None, "4"]:
        sys.exit(f"FAIL one stream as the film is, then one with the other sound; asked for {sounds}")
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
