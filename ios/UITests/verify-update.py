"""Run in a clean iPhone Simulator after ios/build.sh simulator: verify-update.py DEVICE"""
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
        if uri.path == "/__response":
            try:
                return self.reply(json.loads((self.server.directory / "response.json").read_text()))
            except FileNotFoundError:
                return self.reply({})
        super().do_GET()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.device = sys.argv[1]
        server.daemon_threads = True
        server.film = subs.Film("ffmpeg", Path(folder), "h264", 0)
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            return subprocess.call([
                "xcodebuild", "-project", "OKPlayerRemote.xcodeproj", "-scheme", "OKPlayerRemote",
                "-configuration", "Debug", "-destination", f"id={server.device}",
                "-only-testing:OKPlayerRemoteUITests/UpdateTests",
                "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_UPDATE_TEST",
                "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=IOS,
                env=dict(os.environ, TEST_RUNNER_OKP_UPDATE_SERVER=f"http://127.0.0.1:{server.server_port}"))
        finally:
            server.film.stop()
            server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
