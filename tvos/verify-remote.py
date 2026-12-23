#!/usr/bin/env python3
"""Drive the app in a tvOS Simulator as a phone would, against a synthetic Jellyfin.

Usage: verify-remote.py --app-port PORT --server-port PORT --code-file FILE [--ffmpeg PATH]

Everything stays on loopback. Build with `tvos/build.sh simulator`, install the app, then
set its defaults `OKPTestServer` (http://127.0.0.1:SERVER_PORT) and `OKPTestPort`
(PORT). Start this script, open the app and turn on Phone Remote. When it asks, write the
six digits from the TV screen into FILE.
"""
import argparse
import importlib.util
import json
from http.server import ThreadingHTTPServer
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from threading import Thread
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("fake", ROOT / "scripts/tests/serve-fake-jellyfin.py")
fake = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fake)
MOVIE = fake.hover.MOVIE
SECONDS = 120


class Jellyfin(fake.Fixture):
    """The shared fixture plus an approved Quick Connect and one HLS presentation."""

    def send_response(self, code, message=None):
        if code >= 400:
            print(f"     the server refused {self.command} {urllib.parse.urlsplit(self.path).path} with {code}", flush=True)
        super().send_response(code, message)

    def do_POST(self):
        if self.path == "/Users/AuthenticateWithQuickConnect":
            self.rfile.read(int(self.headers["Content-Length"]))
            self.reply({"ServerId": "a609c45521834c4792f30218c99c56e5", "AccessToken": "fixture",
                        "User": {"Name": "Viewer", "Id": "367d08cda7cd4011b0aa63b0c2958c27"}})
        else:
            super().do_POST()

    def do_DELETE(self):
        self.server.stopped += 1
        self.reply(b"", status=204)

    def do_GET(self):
        # The app writes an id with or without hyphens.
        path = urllib.parse.urlsplit(self.path).path.replace(str(uuid.UUID(MOVIE)), MOVIE)
        if path == "/QuickConnect/Connect":
            self.reply({"Authenticated": True})
        elif path == f"/Items/{MOVIE}/PlaybackInfo":
            self.reply({"MediaSources": [{"Id": fake.hover.EDITION, "Protocol": "File", "Container": "mkv",
                                          "SupportsTranscoding": True, "RunTimeTicks": SECONDS * 10_000_000}]})
        elif path == f"/Videos/{MOVIE}/master.m3u8":
            self.reply(b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.42C01F,mp4a.40.2\","
                       b"RESOLUTION=640x360\nmain.m3u8\n", "application/vnd.apple.mpegurl")
        elif path == f"/Videos/{MOVIE}/main.m3u8":
            self.reply((self.server.hls / "main.m3u8").read_bytes(), "application/vnd.apple.mpegurl")
        elif match := re.fullmatch(rf"/Videos/{MOVIE}/(hls1/main/\d+\.ts)", path):
            self.reply((self.server.hls / match[1]).read_bytes(), "video/mp2t")
        else:
            super().do_GET()


def make_stream(ffmpeg, folder):
    (folder / "hls1/main").mkdir(parents=True)
    subprocess.run([ffmpeg, "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", f"testsrc2=s=640x360:r=24:d={SECONDS}",
                    "-f", "lavfi", "-i", f"sine=frequency=440:sample_rate=48000:duration={SECONDS}",
                    "-c:v", "libx264", "-profile:v", "baseline", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                    "-g", "96", "-sc_threshold", "0", "-c:a", "aac", "-ac", "2", "-f", "hls", "-hls_time", "4",
                    "-hls_playlist_type", "vod", "-hls_base_url", "hls1/main/", "-hls_segment_filename", "hls1/main/%d.ts", "main.m3u8"],
                   cwd=folder, check=True)


class Phone:
    def __init__(self, port):
        self.base, self.token, self.log = f"http://127.0.0.1:{port}", "", []

    def ask(self, path, body=None):
        headers = {"Host": "okplayer.local", "Authorization": f"Bearer {self.token}"}
        data = None
        if body is not None:
            data, headers["Content-Type"] = json.dumps(body).encode(), "application/json"
        request = urllib.request.Request(self.base + path, data, headers)
        try:
            with urllib.request.urlopen(request, timeout=20) as reply:
                return reply.status, json.load(reply)
        except urllib.error.HTTPError as error:
            return error.code, json.load(error)

    def command(self, action, value=None):
        body = {"id": str(uuid.uuid4()), "action": action}
        if value is not None:
            body["value"] = value
        status, state = self.ask("/v1/command", body)
        check(status == 200, f"{action} is answered with the state")
        return state

    def play(self, item, start):
        status, state = self.ask("/v1/play", {"id": str(uuid.uuid4()), "item": item, "start": start})
        check(status == 202 and state["status"] == "opening", f"play from {start} is opening")

    def wait(self, what, done, seconds=40):
        end = time.monotonic() + seconds
        while True:
            state = self.ask("/v1/state")[1]
            if done(state):
                print(f"ok   {what}", flush=True)
                return state
            if time.monotonic() > end:
                raise SystemExit(f"FAIL {what}: {json.dumps(state)}")
            time.sleep(0.3)


def check(good, what):
    print(("ok   " if good else "FAIL ") + what, flush=True)
    if not good:
        raise SystemExit(1)


def wait_for_app(phone):
    print("open the app and turn on Phone Remote", flush=True)
    for _ in range(600):
        try:
            return phone.ask("/v1/info")[1]
        except (OSError, ValueError):
            time.sleep(0.5)
    raise SystemExit("FAIL the app does not listen")


def pair(phone, code_file):
    client = str(uuid.uuid4())
    for _ in range(3):
        code_file.unlink(missing_ok=True)
        status, asked = phone.ask("/v1/pair", {"client_id": client, "client_name": "Test iPhone"})
        check(status == 202, "the TV shows a code")
        print("write the six digits into the code file", flush=True)
        end = time.monotonic() + 58
        while time.monotonic() < end and not code_file.exists():
            time.sleep(0.2)
        if code_file.exists():
            time.sleep(0.2)
            code = re.sub(r"\D", "", code_file.read_text())
            status, reply = phone.ask("/v1/pair/confirm", {"pairing_id": asked["pairing_id"], "code": code})
            check(status == 200, "the code from the screen pairs the phone")
            phone.token = reply["token"]
            return
    raise SystemExit("FAIL nobody read the code")


def flow(phone, code_file, server):
    info = wait_for_app(phone)
    check(info["platform"] == "tvos", "the player is an Apple TV")
    check(info["capabilities"] == ["browse", "search", "play", "transport"], "it lists only what it can do")
    pair(phone, code_file)
    top = phone.ask("/v1/browse")[1]["items"]
    check([item["role"] for item in top] == ["continue", "movies", "shows"], "no YouTube folder")
    check(phone.ask("/v1/search?source=youtube&q=x")[0] == 503, "no YouTube search")
    # The library may still be loading right after the launch.
    for _ in range(20):
        status, films = phone.ask("/v1/browse?node=jellyfin.movies")
        if status == 200:
            break
        time.sleep(1)
    film = next(item["id"] for item in films["items"] if item["title"] == "Last Local")
    shows = phone.ask("/v1/search?source=jellyfin&q=midnight")[1]["items"]
    check(shows[0]["title"] == "Midnight Line", "a show is found by its name")

    phone.play(film, "resume")
    state = phone.wait("the film plays from its resume point",
                       lambda s: s["status"] == "playing" and s["position"] >= 29 and s["duration"])
    check(state["item"]["title"] == "Last Local" and abs(state["duration"] - SECONDS) < 2, "Now Playing names it")
    phone.wait("the picture moves", lambda s: s["position"] > state["position"] + 2)
    check(phone.command("pause")["status"] == "paused", "pause")
    held = phone.ask("/v1/state")[1]["position"]
    time.sleep(1.5)
    check(abs(phone.ask("/v1/state")[1]["position"] - held) < 0.3, "it stays paused")
    check(abs(phone.command("seek", 80)["position"] - 80) < 3, "seek")
    back = phone.command("skip", -20)["position"]
    check(abs(back - 60) < 4, f"skip back (now at {back:.1f})")
    phone.command("play")
    phone.wait("it plays on from there", lambda s: s["status"] == "playing" and 58 < s["position"] < 75)
    before = phone.ask("/v1/state")[1]
    after = phone.command("volume", 20)
    check((after["volume"], after["status"]) == (before["volume"], "playing"), "volume changes nothing and is no error")

    phone.play(film, "beginning")
    phone.wait("another choice replaces it, from the beginning",
               lambda s: s["status"] == "playing" and 0.5 < s["position"] < 15)
    check(phone.command("stop")["status"] == "idle", "stop goes back to the library")
    phone.wait("nothing plays", lambda s: s["status"] == "idle" and s["item"] is None)
    time.sleep(1)
    check(server.stopped >= 2, "both streams were given back to the server")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--app-port", type=int, required=True)
    parser.add_argument("--server-port", type=int, required=True)
    parser.add_argument("--code-file", type=Path, required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder, \
            ThreadingHTTPServer(("127.0.0.1", args.server_port), Jellyfin) as server:
        server.hls = Path(folder)
        make_stream(args.ffmpeg, server.hls)
        server.fixture = (fake.movie(SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        flow(Phone(args.app_port), args.code_file, server)
        print("PASSED", flush=True)
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
