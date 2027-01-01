#!/usr/bin/env python3
"""Run HomeTests in an iPhone Simulator against a synthetic Jellyfin and a pretend player on loopback.

Usage: verify-home.py DEVICE PROGRAM [XCODEBUILD ARGUMENT ...]

DEVICE is the id of a Simulator from `xcrun simctl list devices iOS`. The app is removed from it
first. PROGRAM is rust/target/debug/okp-remote-check after `cargo build -p okp-remote-check` in
rust/. Run `ios/build.sh simulator` once before, for the library and the Xcode project. Other
arguments go to xcodebuild, like `-derivedDataPath .build-xcode`. No window opens.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
from threading import Thread
from urllib.parse import parse_qs, urlsplit

IOS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("remote", IOS.parent / "tvos/verify-remote.py")
remote = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote)
fake = remote.fake
HOME_VIDEOS = "7f7f511162bd420abe5bf5d3d76b28fb"
SONGS = "9f7f511162bd420abe5bf5d3d76b28fb"
GARDEN = "af7f511162bd420abe5bf5d3d76b28fb"


class Jellyfin(remote.Jellyfin):
    """Films and shows, and two libraries without a tab on the phone: home videos and music."""

    def log_message(self, *_):
        pass

    def do_GET(self):
        uri = urlsplit(self.path)
        parent = parse_qs(uri.query).get("parentId", [""])[0].replace("-", "")
        path = uri.path.replace("-", "")
        if uri.path == "/UserViews":
            views = [("Movies", fake.hover.FOLDER, "movies"), ("Shows", fake.SHOWS, "tvshows"),
                     ("Home Videos", HOME_VIDEOS, "homevideos"), ("Songs", SONGS, "music")]
            self.rows(*[{"Name": name, "Id": item, "Type": "CollectionFolder", "CollectionType": kind}
                        for name, item, kind in views])
        elif path.endswith("/Ancestors"):
            # The core shows nothing whose library it does not know.
            item = path.split("/")[2]
            above = {fake.SHOW: fake.SHOWS, fake.NEXT: fake.SHOWS, GARDEN: HOME_VIDEOS}.get(item, fake.hover.FOLDER)
            self.reply([{"Id": above, "Type": "CollectionFolder", "Name": "Library"}])
        elif uri.path == "/UserItems/Resume":
            self.rows(*[self.server.fixture[0]] * (parent == fake.hover.FOLDER))
        elif uri.path == "/Shows/NextUp":
            self.rows(fake.following(self.server.fixture[0]))
        elif path.endswith("/Similar"):
            self.rows()
        elif uri.path == "/Items" and parent == HOME_VIDEOS:
            self.rows({"Id": GARDEN, "ParentId": HOME_VIDEOS, "Name": "Garden", "Type": "Video", "MediaType": "Video"})
        else:
            super().do_GET()


def main():
    if len(sys.argv) < 3 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    device, program, *arguments = sys.argv[1:]
    subprocess.run(["xcrun", "simctl", "bootstatus", device, "-b"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["xcrun", "simctl", "uninstall", device, "com.befeast.okplayer.remote"], check=False)
    player = subprocess.Popen([program, "player", "--name", "Desk Mac", "--platform", "macos", "--code", "KTWZBX", "--exit-with-stdin"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    port = json.loads(player.stdout.readline())["port"]
    Thread(target=lambda: [None for _ in player.stdout], daemon=True).start()
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
            server.film, server.fixture = None, (fake.movie(120), {}, b"", b"")
            server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
            Thread(target=server.serve_forever, daemon=True).start()
            # xcodebuild hands variables with this prefix to the tests, without it.
            env = dict(os.environ, TEST_RUNNER_OKP_HOME_SERVER=f"http://127.0.0.1:{server.server_port}",
                       TEST_RUNNER_OKP_HOME_PLAYER=f"127.0.0.1:{port}")
            result = subprocess.run(
                ["xcodebuild", "-project", "OKPlayerRemote.xcodeproj", "-scheme", "OKPlayerRemote", "-configuration", "Debug",
                 "-destination", f"id={device}", "-only-testing:OKPlayerRemoteUITests",
                 "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *arguments, "test"], cwd=IOS, env=env)
            server.shutdown()
    finally:
        player.stdin.close()
        player.wait(10)
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
