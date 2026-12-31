#!/usr/bin/env python3
"""Run SubtitlePlaceTests in a tvOS Simulator against a synthetic Jellyfin with a black film.

Usage: verify-lines.py DEVICE [XCODEBUILD ARGUMENT ...]

DEVICE is the id of a Simulator from `xcrun simctl list devices tvOS`. Run
`tvos/build.sh simulator` once before, for the static library and the Xcode project. Other
arguments go to xcodebuild, like `-derivedDataPath .build-xcode`. No window opens. It needs ffmpeg
and takes about a minute and a half.

The film has two English tracks with a line for every second, so the app shows its own menu.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
from threading import Thread

TVOS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("remote", TVOS / "verify-remote.py")
remote = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote)
remote.SECONDS = 300


class Film(remote.Server):
    """Black, so that in a picture of the screen only the line is bright."""

    def make(self):
        remote.run(self.ffmpeg, "-f", "lavfi", "-i", "color=c=black:s=1920x1080:r=24", "-f", "lavfi", "-i",
                   "anullsrc=r=48000:cl=stereo", "-t", remote.SECONDS, "-c:v", "libx264", "-preset", "ultrafast",
                   "-pix_fmt", "yuv420p", "-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-c:a", "ac3", self.source)

    def streams(self):
        text = {"Type": "Subtitle", "Codec": "subrip", "Language": "eng", "IsTextSubtitleStream": True}
        return super().streams()[:2] + [dict(text, Index=2), dict(text, Index=3, Title="Commentary")]

    def text(self, index):
        clock = lambda second: f"00:{second // 60:02}:{second % 60:02}"
        return "\n".join(f"{n + 1}\n{clock(n)},000 --> {clock(n)},900\nSecond {n}.\n" for n in range(remote.SECONDS))


class Jellyfin(remote.Jellyfin):
    def log_message(self, *_):
        pass


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    # Without this a check that is killed leaves its film behind, up to a gigabyte.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.film, server.text_delay = Film("ffmpeg", Path(folder), "h264", 0), 0
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        # xcodebuild hands variables with this prefix to the tests, without it.
        env = dict(os.environ, TEST_RUNNER_OKP_LINES_PORT=str(server.server_port))
        try:
            return subprocess.run(
                ["xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
                 "-destination", f"id={sys.argv[1]}", "-only-testing:OKPlayerTVUITests/SubtitlePlaceTests",
                 "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=TVOS, env=env).returncode
        finally:
            server.shutdown()
            server.film.stop()


if __name__ == "__main__":
    sys.exit(main())
