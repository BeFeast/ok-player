"""After tvos/build.sh simulator: python3 tvos/UITests/verify-update.py DEVICE"""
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

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("intro", HERE / "verify-intro.py")
intro = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(intro)
remote = intro.remote


class Jellyfin(intro.Jellyfin):
    def do_GET(self):
        uri = urlsplit(self.path)
        if getattr(self.server, "case", None) == "episode":
            if uri.path == "/UserItems/Resume":
                if remote.fake.SHOWS in self.path.replace("-", ""):
                    return self.rows(remote.fake.episode(self.server.fixture[0]))
                return self.rows()
            if uri.path == "/Items" and "sortBy=" in self.path and "ids=" not in self.path:
                return self.rows()
            if uri.path.startswith(("/Videos/", "/MediaSegments/")) or uri.path.endswith("/PlaybackInfo"):
                self.path = self.path.replace(str(uuid.UUID(remote.fake.EPISODE)), remote.fake.EPISODE)
                self.path = self.path.replace(remote.fake.EPISODE, remote.MOVIE)
        if uri.path == "/Items" and parse_qs(uri.query).get("ids", [""])[0].replace("-", "") == remote.MOVIE:
            return self.rows(self.server.fixture[0])
        if uri.path.startswith("/__case/"):
            # Each test gets a fresh defaults suite. Discard the previous suite's
            # files before launch, but retain them across the simulated install.
            container = subprocess.run(
                ["xcrun", "simctl", "get_app_container", self.server.device, "com.befeast.okplayer.tv", "data"],
                capture_output=True, text=True, timeout=10)
            if container.returncode == 0 and container.stdout.strip():
                directory = Path(container.stdout.strip()) / "Library/Caches/Update"
                for name in ("request.json", "response.json"):
                    (directory / name).unlink(missing_ok=True)
        if uri.path == "/__clear":
            self.server.events = []
            return self.reply({})
        if uri.path == "/__request":
            container = subprocess.check_output(
                ["xcrun", "simctl", "get_app_container", self.server.device, "com.befeast.okplayer.tv", "data"],
                text=True, timeout=10).strip()
            self.server.directory = Path(container) / "Library/Caches/Update"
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
        server.film, server.text_delay = remote.Server("ffmpeg", Path(folder), "h264", 0), 0
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            return subprocess.call([
                "xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
                "-destination", f"id={server.device}", "-only-testing:OKPlayerTVUITests/UpdateFlowTests",
                "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_INTRO_TEST OKP_UPDATE_TEST",
                "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=HERE.parent,
                env=dict(os.environ, TEST_RUNNER_OKP_UPDATE_PORT=str(server.server_port)))
        finally:
            server.film.stop()
            server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
