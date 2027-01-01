"""Run in a clean iPhone Simulator after ios/build.sh simulator: verify-update.py DEVICE [--phone-helper PROGRAM]"""
from http.server import ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.parse import parse_qs, urlsplit
import uuid

IOS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("subs", IOS / "UITests/verify-subtitles.py")
subs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(subs)
remote = subs.remote


class Jellyfin(subs.Jellyfin):
    def do_GET(self):
        uri = urlsplit(self.path)
        if uri.path == "/Items" and parse_qs(uri.query).get("ids", [""])[0].replace("-", "") == remote.MOVIE:
            return self.rows(self.server.fixture[0])
        if uri.path.startswith("/__request/"):
            container = subprocess.check_output(
                ["xcrun", "simctl", "get_app_container", self.server.device, "com.befeast.okplayer.remote", "data"],
                text=True, timeout=10).strip()
            suite = str(uuid.UUID(uri.path.split("/")[-1])).upper()
            self.server.directory = Path(container) / "Library/Caches/Update" / suite
            request = dict(version=1, id=str(uuid.uuid4()).upper(), build=102, createdAt=int(time.time()))
            (self.server.directory / "request.json").write_text(json.dumps(request))
            return self.reply(request)
        if uri.path == "/__trace":
            return self.reply([p.read_text() for p in sorted(self.server.directory.glob("trace-*"))])
        if uri.path == "/__response":
            try:
                return self.reply(json.loads((self.server.directory / "response.json").read_text()))
            except FileNotFoundError:
                return self.reply({})
        super().do_GET()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    args = sys.argv[2:]
    helper = None
    if args[:1] == ["--phone-helper"]:
        helper, args = args[1], args[2:]
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.device = sys.argv[1]
        server.daemon_threads = True
        server.film = subs.Film("ffmpeg", Path(folder), "h264", 0)
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        player = None
        env = dict(os.environ, TEST_RUNNER_OKP_UPDATE_SERVER=f"http://127.0.0.1:{server.server_port}")
        env["TEST_RUNNER_OKP_TEST_MOVIES"] = remote.fake.hover.FOLDER
        try:
            if helper:
                player = subprocess.Popen(
                    [helper, "player", "--name", "Desk Mac", "--platform", "macos", "--code", "KTWZBX",
                     "--exit-with-stdin"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                port = json.loads(player.stdout.readline())["port"]
                env["TEST_RUNNER_OKP_UPDATE_PLAYER"] = f"127.0.0.1:{port}"
                Thread(target=lambda: player.stdout.read(), daemon=True).start()
            return subprocess.call([
                "xcodebuild", "-project", "OKPlayerRemote.xcodeproj", "-scheme", "OKPlayerRemote",
                "-configuration", "Debug", "-destination", f"id={server.device}",
                "-only-testing:OKPlayerRemoteUITests/UpdateTests",
                "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_UPDATE_TEST",
                "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *args, "test"], cwd=IOS, env=env)
        finally:
            server.film.stop()
            server.shutdown()
            if player:
                player.stdin.close()
                player.wait(timeout=10)


if __name__ == "__main__":
    sys.exit(main())
