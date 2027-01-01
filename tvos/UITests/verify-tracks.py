#!/usr/bin/env python3
"""Run TrackMenuTests in a tvOS Simulator against a synthetic Jellyfin with a black, silent film.

Usage: verify-tracks.py DEVICE [XCODEBUILD ARGUMENT ...]

The same preparation as verify-lines.py. The film has two sounds, and English
subtitles twice: full and for the hard of hearing. The Siri Remote's buttons choose from both lists. The server
says which sound the app asked for, and the clock of the player that the film went on at the same second. The pictures of both lists are kept in the test result.
"""
import importlib.util
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
from urllib.parse import parse_qs, urlsplit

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


class Jellyfin(lines.Jellyfin):
    """Keeps in one list, in order, the streams, their parts and the clock of the player."""

    def do_GET(self):
        uri = urlsplit(self.path)
        events = self.server.events
        if uri.path.startswith("/__sample/"):
            event, second = uri.path.split("/")[-2:]
            events.append((event, float(second)))
            return self.reply({})
        if uri.path.startswith("/__case/"):
            self.server.events = self.server.cases[uri.path.split("/")[-1]] = []
            return self.reply({})
        if uri.path == "/__looks":
            return self.reply([sum(event == "playing" for event, _ in events)])
        if uri.path == "/__state":
            last = max((at for at, (event, _) in enumerate(events) if event == "stream"), default=0)
            stood = [second for event, second in events[last:] if event == "paused"]
            return self.reply({"parts": sum(event == "part" for event, _ in events[last:]),
                               "heard": sum(event == "heard" for event, _ in events), "paused": stood[-1] if stood else None})
        sound = parse_qs(uri.query).get("AudioStreamIndex", [None])[0]
        if uri.path.endswith("/master.m3u8"):
            events.append(("stream", sound))
        elif "/hls1/main/" in uri.path:
            events.append(("part", sound))
        super().do_GET()


def judge(events):
    """One sentence about what is wrong. None: the other sound plays from the same second."""
    streams = [at for at, (event, _) in enumerate(events) if event == "stream"]
    sounds = [events[at][1] for at in streams]
    if sounds != [None, "4"]:
        return f"one stream as the film is, then one with the other sound; asked for {sounds}"
    before = [second for event, second in events[:streams[1]] if event == "playing"]
    after = [second for event, second in events[streams[1]:] if event == "playing"]
    if not before or len(after) < 8 or after[-1] - after[0] < 2:
        return f"the film does not play on: {len(before)} looks before, then {after[:3]} to {after[-3:]}"
    if ("part", "4") not in events[streams[1]:]:
        return "no part of the other sound was asked for"
    if abs(after[0] - before[-1]) > 1:
        return f"the film went from {before[-1]:.2f} to {after[0]:.2f} s"
    print(f"ok   the other sound from {before[-1]:.2f} to {after[0]:.2f} s, on to {after[-1]:.2f} s", flush=True)
    return None


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        server.events, server.cases = [], {}
        server.film, server.text_delay = Film("ffmpeg", Path(folder), "h264", 0), 0
        server.fixture = (remote.fake.movie(remote.SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ, TEST_RUNNER_OKP_TRACKS_PORT=str(server.server_port))
        result = subprocess.run(
            ["xcodebuild", "-project", "OKPlayerTV.xcodeproj", "-scheme", "OKPlayerTV", "-configuration", "Release",
             "-destination", f"id={sys.argv[1]}", "-only-testing:OKPlayerTVUITests/TrackMenuTests",
             "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) OKP_INTRO_TEST OKP_TRACKS_TEST",
             "CODE_SIGN_IDENTITY=-", "ARCHS=arm64", *sys.argv[2:], "test"], cwd=HERE.parent, env=env)
        server.film.stop()
        server.shutdown()
    wrong = judge(server.cases.get("remote", []))
    if wrong:
        print(f"FAIL {wrong}", flush=True)
    return result.returncode or bool(wrong)


if __name__ == "__main__":
    sys.exit(main())
