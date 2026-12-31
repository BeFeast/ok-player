#!/usr/bin/env python3
"""Run SubtitleTests in an iPhone Simulator against a synthetic Jellyfin on loopback.

Usage: verify-subtitles.py DEVICE [XCODEBUILD ARGUMENT ...]

The film has two English tracks and a Hebrew one, each with a word of its own, and the test reads
the words in a picture of the screen. DEVICE is the id of a Simulator from `xcrun simctl list devices iOS`.
The app is removed from it first. Run `ios/build.sh simulator` once before, for the library and the
Xcode project. Other arguments go to xcodebuild, like `-derivedDataPath .build-xcode`. Needs ffmpeg.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
from threading import Thread

IOS = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("home", IOS / "UITests/verify-home.py")
home = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(home)
remote = home.remote
SAID = {2: "ALPHA", 3: "דוד CHARLIE אמר שלום", 5: "BRAVO"}


class Film(remote.Server):
    def streams(self):
        text = [(2, "eng", {}), (3, "heb", {}), (5, "eng", {"Title": "Commentary"})]
        return [row for row in super().streams() if row["Type"] != "Subtitle"] + [
            {"Type": "Subtitle", "Index": index, "Codec": "subrip", "Language": language,
             "IsTextSubtitleStream": True, **more} for index, language, more in text]

    def text(self, index):
        time = lambda second: f"00:{second // 60:02}:{second % 60:02},000"
        return "\n".join(f"{n + 1}\n{time(n * 5)} --> {time(n * 5 + 5)}\n{SAID[index]}\n" for n in range(remote.SECONDS // 5))


class Jellyfin(home.Jellyfin):
    def do_GET(self):
        if match := re.search(r"/Subtitles/(\d+)/0/Stream\.srt", self.path):
            self.reply(self.server.film.text(int(match[1])).encode(), "text/plain")
        else:
            super().do_GET()


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    device, *arguments = sys.argv[1:]
    subprocess.run(["xcrun", "simctl", "bootstatus", device, "-b"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["xcrun", "simctl", "uninstall", device, "com.befeast.okplayer.remote"], check=False)
    # Without this a check that is killed leaves its film behind, up to a gigabyte.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.daemon_threads, server.block_on_close = True, False
        server.film = Film("ffmpeg", Path(folder), "h264", 0)
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        # xcodebuild hands variables with this prefix to the tests, without it.
        env = dict(os.environ, TEST_RUNNER_OKP_SUBTITLE_SERVER=f"http://127.0.0.1:{server.server_port}")
        try:
            return subprocess.run(
                ["xcodebuild", "-project", "OKPlayerRemote.xcodeproj", "-scheme", "OKPlayerRemote", "-configuration", "Debug",
                 "-destination", f"id={device}", "-only-testing:OKPlayerRemoteUITests/SubtitleTests",
                 "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *arguments, "test"], cwd=IOS, env=env).returncode
        finally:
            server.film.stop()
            server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
