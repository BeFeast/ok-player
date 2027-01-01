#!/usr/bin/env python3
"""Drive the app in a tvOS Simulator as a phone would, against a synthetic Jellyfin.

Usage: verify-remote.py --phone PROGRAM --app-port PORT --server-port PORT --code-file FILE [--ffmpeg PATH]
                        [--film hevc|h264|hdr10] [--slow FACTOR]

Everything stays on loopback. Build with `tvos/build.sh simulator`, install the app, then
set its defaults `OKPTestServer` (http://127.0.0.1:SERVER_PORT) and `OKPTestPort`
(PORT). Start this script, open the app and turn on Phone Remote. When it asks, write the
six letters from the TV screen into FILE.

PROGRAM is the test phone, rust/target/debug/okp-remote-check after
`cargo build -p okp-remote-check` in rust/.

The server copies or encodes with ffmpeg on demand, starts again after a jump, and hands
out a segment once the next one has begun, as Jellyfin 12.4 does (DynamicHlsController).
A Simulator's player refuses HDR, so `hdr10` checks there that the TV asks for H.264.
`--slow` holds an encoder to FACTOR times real time, for a server that is slower than this
computer.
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
import threading
from threading import Thread
import time
import urllib.parse
import uuid

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("fake", ROOT / "scripts/tests/serve-fake-jellyfin.py")
fake = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fake)
MOVIE = fake.hover.MOVIE
SECONDS = 120


class Server:
    """One film and the ffmpeg job of the current play session."""

    def __init__(self, ffmpeg, folder, film, slow):
        self.ffmpeg, self.folder, self.film, self.slow = ffmpeg, folder, film, slow
        self.source = folder / "film.mkv"
        self.rate = 15_000_000 if film == "h264" else 9_000_000
        self.codec = "h264" if film == "h264" else "hevc"
        self.lock = threading.Lock()
        self.job, self.first, self.key, self.out = None, 0, None, None
        self.starts, self.encodes, self.at, self.asked = 0, 0, None, []
        # The sounds that were asked for, and those that this server does not give.
        self.sounds, self.refused = [], set()
        self.make()
        require_silent_audio(ffmpeg, self.source)

    def make(self):
        ffmpeg, folder, film = self.ffmpeg, self.folder, self.film
        x265 = "log-level=error:keyint=48:min-keyint=48:scenecut=0:open-gop=0:repeat-headers=1"
        if film == "hdr10":
            x265 += (":hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:max-cll=1000,400:"
                     "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)")
        video = ["-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p10le", "-x265-params", x265]
        if film == "h264":
            video = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "48",
                     "-keyint_min", "48", "-sc_threshold", "0"]
        # Ten encoded seconds, repeated without encoding them again.
        part = folder / "part.mkv"
        run(ffmpeg, "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=24:d=10", *video, part)
        run(ffmpeg, "-stream_loop", "-1", "-i", part, "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
            "-map", "0:v", "-map", "1:a", "-map", "1:a",
            "-t", SECONDS, "-c:v", "copy", "-c:a", "ac3" if film == "h264" else "flac", "-ac", "2", self.source)

    def streams(self):
        hevc = self.film != "h264"
        return [
            {"Type": "Video", "Index": 0, "Codec": self.codec, "Profile": "Main 10" if hevc else "High",
             "PixelFormat": "yuv420p10le" if hevc else "yuv420p", "BitDepth": 10 if hevc else 8, "IsAVC": not hevc,
             "Level": 120 if hevc else 40, "Width": 1920, "Height": 1080, "BitRate": self.rate,
             "VideoRangeType": "HDR10" if self.film == "hdr10" else "SDR"},
            {"Type": "Audio", "Index": 1, "Codec": "flac" if hevc else "ac3", "Channels": 2, "Language": "eng"},
            {"Type": "Subtitle", "Index": 2, "Codec": "subrip", "Language": "eng", "IsTextSubtitleStream": True},
            {"Type": "Subtitle", "Index": 3, "Codec": "subrip", "Language": "heb", "IsTextSubtitleStream": True},
            {"Type": "Subtitle", "Index": 4, "Codec": "PGSSUB", "Language": "eng", "IsTextSubtitleStream": False},
            {"Type": "Audio", "Index": 5, "Codec": "flac" if hevc else "ac3", "Channels": 2, "Language": "heb"},
        ]

    def text(self, index):
        """A line for every second that says which second it is."""
        said = "Second {}." if index == 2 else "שנייה {}, David."
        return "\n".join(f"{n + 1}\n00:{n // 60:02}:{n % 60:02},000 --> 00:{n // 60:02}:{n % 60:02},900\n{said.format(n)}\n"
                         for n in range(SECONDS))

    def copies(self, query):
        return self.codec in query["VideoCodec"].split(",") and (
            self.codec == "h264" or int(query["MaxVideoBitDepth"]) >= 10) \
            and int(query.get("VideoBitrate", self.rate)) >= self.rate \
            and query.get("AllowVideoStreamCopy") != "false"

    def sound(self, query):
        """The place of the asked sound among those of the file. An unknown number breaks the stream."""
        sounds = [stream["Index"] for stream in self.streams() if stream["Type"] == "Audio"]
        return sounds.index(int(query["AudioStreamIndex"])) if "AudioStreamIndex" in query else 0

    def length(self, query):
        return int(query["SegmentLength"])

    def segment(self, number, query):
        copy, ext = self.copies(query), query["SegmentContainer"]
        key = (copy, ext, self.sound(query))
        with self.lock:
            if key != self.key:
                self.stop()
                self.key, self.out = key, None
            path = lambda n: self.out / f"{n}.{ext}"
            if number < 0 and self.out and path(-1).exists():
                return path(-1).read_bytes()
            wanted = max(number, 0)
            written = [n for n in range(self.first, self.first + 400) if self.out and path(n).exists()]
            last = written[-1] if written else None
            running = self.job and self.job.poll() is None
            if not (last is not None and path(wanted).exists()) and (
                    number < 0 or last is None and not running or wanted < self.first
                    or last is not None and wanted - last > 24 // self.length(query)):
                self.start(wanted, copy, ext, query)
        while True:
            done = self.job.poll() is not None
            if path(wanted).exists() and (done or path(wanted + 1).exists()):
                return path(number).read_bytes()
            if done:
                raise OSError("ffmpeg stopped before the segment")
            time.sleep(0.1)

    def start(self, number, copy, ext, query):
        self.stop()
        self.starts += 1
        self.encodes += not copy
        self.first, self.out = number, self.folder / f"job{self.starts}"
        self.out.mkdir()
        length = self.length(query)
        self.at = number * length
        seek = ["-ss", str(number * length), *(["-noaccurate_seek"] if copy else [])] if number else []
        rate = ["-readrate", str(self.slow)] if self.slow and not copy else []
        video = ["-c:v", "copy", *(["-tag:v", "hvc1"] if self.codec == "hevc" else [])] if copy else [
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-b:v", "8M",
            "-force_key_frames", f"expr:gte(t,n_forced*{length})",
            "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709"]
        audio = ["-c:a", "copy"] if query["AudioCodec"] == "ac3" else ["-c:a", "aac", "-ac", "2", "-b:a", "192k"]
        kind = ["-hls_segment_type", "fmp4", "-hls_fmp4_init_filename", "-1.mp4", "-hls_segment_options",
                "movflags=+frag_discont+skip_sidx"] if ext == "mp4" else ["-hls_segment_type", "mpegts"]
        self.job = subprocess.Popen(
            [self.ffmpeg, "-nostdin", "-loglevel", "error", *rate, *seek, "-i", str(self.source),
             "-map", "0:v:0", "-map", f"0:a:{self.sound(query)}", *video, *audio,
             "-copyts", "-avoid_negative_ts", "disabled", "-f", "hls", "-max_delay", "5000000",
             "-hls_time", str(length), *kind, "-start_number", str(number), "-hls_playlist_type", "vod",
             "-hls_list_size", "0", "-hls_segment_filename", str(self.out / f"%d.{ext}"), str(self.out / "list.m3u8")],
            cwd=self.out)

    def stop(self):
        if self.job and self.job.poll() is None:
            self.job.kill()
            self.job.wait()

    def playlist(self, query, raw):
        length, ext = self.length(query), query["SegmentContainer"]
        lines = ["#EXTM3U", "#EXT-X-PLAYLIST-TYPE:VOD", f"#EXT-X-VERSION:{7 if ext == 'mp4' else 3}",
                 f"#EXT-X-TARGETDURATION:{length}", "#EXT-X-MEDIA-SEQUENCE:0"]
        if ext == "mp4":
            lines.append(f'#EXT-X-MAP:URI="hls1/main/-1.mp4?{raw}&runtimeTicks=0"')
        for number in range(SECONDS // length):
            lines += [f"#EXTINF:{length:.6f}, nodesc", f"hls1/main/{number}.{ext}?{raw}"]
        return "\n".join([*lines, "#EXT-X-ENDLIST", ""])

    def master(self, query, raw):
        encoded = ('#EXT-X-STREAM-INF:BANDWIDTH=9192000,VIDEO-RANGE=SDR,CODECS="avc1.640028,mp4a.40.2",'
                   "RESOLUTION=1920x1080,FRAME-RATE=24")
        lines = ["#EXTM3U"]
        if not self.copies(query):
            lines += [encoded, f"main.m3u8?{raw}"]
        elif self.film == "hevc":
            lines += ['#EXT-X-STREAM-INF:BANDWIDTH=9192000,VIDEO-RANGE=SDR,CODECS="hvc1.2.4.L120.B0,mp4a.40.2",'
                      "RESOLUTION=1920x1080,FRAME-RATE=24", f"main.m3u8?{raw}"]
        elif self.film == "hdr10":
            lines += ['#EXT-X-STREAM-INF:BANDWIDTH=9192000,VIDEO-RANGE=PQ,CODECS="hvc1.2.4.L120.B0,mp4a.40.2",'
                      "RESOLUTION=1920x1080,FRAME-RATE=24", f"main.m3u8?{raw}",
                      encoded, f"main.m3u8?{raw}&AllowVideoStreamCopy=false"]
        else:
            # The server's own list of the subtitles. The proxy puts another in its place.
            lines += ['#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",DEFAULT=NO,FORCED=NO,AUTOSELECT=YES,'
                      f'URI="{fake.hover.EDITION}/Subtitles/2/subtitles.m3u8?SegmentLength=30&ApiKey=fixture",LANGUAGE="eng"',
                      '#EXT-X-STREAM-INF:BANDWIDTH=9640000,VIDEO-RANGE=SDR,CODECS="avc1.640028,ac-3",'
                      'RESOLUTION=1920x1080,FRAME-RATE=24,SUBTITLES="subs"', f"main.m3u8?{raw}"]
        return "\n".join([*lines, ""])


def require_silent_audio(ffmpeg, source):
    """Check the encoded track before the Simulator can open it."""
    result = subprocess.run(
        [ffmpeg, "-nostdin", "-hide_banner", "-nostats", "-xerror", "-i", str(source),
         "-map", "0:a:0", "-af", "astats=measure_perchannel=none:measure_overall=Peak_level",
         "-f", "null", "-"], stderr=subprocess.PIPE, text=True, check=True, timeout=45)
    peaks = re.findall(r"Peak level dB: (\S+)", result.stderr)
    if not peaks or not all(float(peak) <= -80 for peak in peaks):
        raise RuntimeError(f"Refusing to play the test film: expected audio at or below -80 dBFS, got {peaks}")


def run(*command):
    subprocess.run([command[0], "-nostdin", "-loglevel", "error", *map(str, command[1:])], check=True)


class Jellyfin(fake.Fixture):
    """The shared fixture plus an approved Quick Connect and one film to stream."""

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
        uri = urllib.parse.urlsplit(self.path)
        path = uri.path.replace(str(uuid.UUID(MOVIE)), MOVIE)
        query = {key: values[0] for key, values in urllib.parse.parse_qs(uri.query).items()}
        film = self.server.film
        if path == "/QuickConnect/Connect":
            self.reply({"Authenticated": True})
        elif path == f"/Items/{MOVIE}/PlaybackInfo":
            self.reply({"MediaSources": [{"Id": fake.hover.EDITION, "Protocol": "File", "Container": "mkv",
                                          "SupportsTranscoding": True, "RunTimeTicks": SECONDS * 10_000_000,
                                          "MediaStreams": film.streams()}]})
        elif path == f"/Videos/{MOVIE}/master.m3u8":
            film.asked.append(query["VideoCodec"])
            film.sounds.append(query.get("AudioStreamIndex"))
            if query.get("AudioStreamIndex") in film.refused:
                self.send_error(500)
                return
            self.reply(film.master(query, uri.query).encode(), "application/vnd.apple.mpegurl")
        elif path == f"/Videos/{MOVIE}/main.m3u8":
            self.reply(film.playlist(query, uri.query).encode(), "application/vnd.apple.mpegurl")
        elif match := re.fullmatch(rf"/Videos/{MOVIE}/{fake.hover.EDITION}/Subtitles/([23])/0/Stream\.srt", path):
            # The first time it reads the whole film to take the text out of it.
            time.sleep(self.server.text_delay)
            self.reply(film.text(int(match[1])).encode(), "text/plain")
        elif match := re.fullmatch(rf"/Videos/{MOVIE}/hls1/main/(-?\d+)\.(ts|mp4)", path):
            asked = time.monotonic()
            try:
                body = film.segment(int(match[1]), query)
            except OSError:
                self.send_error(500)
                return
            print(f"     {match[1]}.{match[2]} after {time.monotonic() - asked:.2f} s", flush=True)
            try:
                self.reply(body, "video/mp4" if match[2] == "mp4" else "video/mp2t")
            except OSError:
                print("     the player no longer wanted it", flush=True)
        else:
            super().do_GET()


class Phone:
    """`okp-remote-check phone`, which pairs and signs as docs/remote-protocol.md says."""

    def __init__(self, program, port, keep=None):
        self.program, self.keep = program, keep
        self.process = subprocess.Popen(
            [program, "phone", "--port", str(port), *(["--keep", str(keep)] if keep else [])],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def run(self, do, **what):
        """One step. `ok` in the answer says whether it worked; see the program's --help."""
        self.process.stdin.write(json.dumps({"do": do, **what}) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise SystemExit("FAIL the test phone has stopped")
        return json.loads(line)

    def ask(self, path, body=None, **how):
        """Signed once the phone is paired. `how` breaks a rule, like signature="bearer"."""
        if body is not None:
            how["body"] = body
        reply = self.run("request", target=path, **how)
        if "status" not in reply:
            raise OSError(f"{path}: {reply}")
        return reply["status"], reply["body"]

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
    for _ in range(3):
        code_file.unlink(missing_ok=True)
        check(phone.run("pair", name="Test iPhone").get("status") == 202, "the TV shows a code")
        print("write the six letters into the code file", flush=True)
        end = time.monotonic() + 58
        while time.monotonic() < end and not code_file.exists():
            time.sleep(0.2)
        if code_file.exists():
            time.sleep(0.2)
            paired = phone.run("code", code=code_file.read_text())
            check(paired["ok"], f"the code from the screen pairs the phone ({paired.get('error', 'yes')})")
            return
    raise SystemExit("FAIL nobody read the code")


def flow(phone, code_file, server):
    info = wait_for_app(phone)
    check(info["platform"] == "tvos", "the player is an Apple TV")
    check(info["capabilities"] == ["browse", "search", "play", "transport", "tracks"], "it lists only what it can do")
    pair(phone, code_file)
    check(phone.ask("/v1/state", signature="bearer")[0] == 401, "a bare key is refused")
    check(phone.ask("/v1/state", channel="plain")[0] == 401, "and so is its signature without TLS")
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

    asked = time.monotonic()
    phone.play(film, "resume")
    while phone.ask("/v1/state")[1]["status"] == "opening":
        time.sleep(0.03)
    first = time.monotonic() - asked
    opened = server.film
    asked_for, jobs, encodes, at = [*opened.asked], opened.starts, opened.encodes, opened.at
    state = phone.wait("the film plays from its resume point",
                       lambda s: s["status"] == "playing" and s["position"] >= 29 and s["duration"])
    check(state["item"]["title"] == "Last Local" and abs(state["duration"] - SECONDS) < 2, "Now Playing names it")
    phone.wait("the picture moves", lambda s: s["position"] > state["position"] + 2)
    print(f"TIME {first:.2f} s from the phone's tap to a playing picture, "
          f"{jobs} ffmpeg starts, {encodes} of them encoding", flush=True)
    copied = opened.film != "hdr10"  # A Simulator shows no HDR.
    check(asked_for == ["h264,hevc" if copied else "h264"],
          f"one request, for {'a copy' if copied else 'H.264'} (asked for {asked_for})")
    check((jobs, encodes) == (1, 0 if copied else 1),
          f"the server {'copies' if copied else 'encodes'} it and starts once")
    check(20 <= at <= 30, f"it starts at the resume point (at {at} s)")
    check(phone.command("pause")["status"] == "paused", "pause")
    held = phone.ask("/v1/state")[1]["position"]
    time.sleep(1.5)
    check(abs(phone.ask("/v1/state")[1]["position"] - held) < 0.3, "it stays paused")
    check(abs(phone.command("seek", 80)["position"] - 80) < 3, "seek")
    back = phone.command("skip", -20)["position"]
    check(abs(back - 60) < 4, f"skip back (now at {back:.1f})")
    phone.command("play")
    phone.wait("it plays on from there", lambda s: s["status"] == "playing" and 58 < s["position"] < 75)
    tracks(phone, opened)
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


def tracks(phone, film):
    """The film plays near 60 s, with its first sound."""
    lists = phone.ask("/v1/state")[1]["tracks"]
    audio, subtitles = ({row["name"]: row["id"] for row in lists[kind]} for kind in ("audio", "subtitles"))
    check([*audio] == ["English", "Hebrew"], f"both sounds have a name: {[*audio]}")
    check([*subtitles] == ["Off", "English", "Hebrew"], f"and the subtitles: {[*subtitles]}")
    check(lists["audio_on"] == audio["English"], "the first sound is on")
    phone.command("track", subtitles["Hebrew"])
    phone.wait("the Hebrew subtitles are on", lambda s: s["tracks"]["subtitles_on"] == subtitles["Hebrew"]
               and not s["tracks"]["pending"])
    for name, paused in [("Hebrew", False), ("English", True)]:
        if paused:
            phone.command("pause")
        place = phone.ask("/v1/state")[1]["position"]
        phone.command("track", audio[name])
        state = phone.wait(f"{name} is heard, {'paused' if paused else 'playing'} as before",
                           lambda s: s["tracks"]["audio_on"] == audio[name] and not s["tracks"]["pending"]
                           and s["status"] == ("paused" if paused else "playing"))
        check(-0.5 < state["position"] - place < (0.5 if paused else 8), f"from {place:.2f} to {state['position']:.2f} s")
        phone.wait("the subtitles stay", lambda s: s["tracks"]["subtitles_on"] == subtitles["Hebrew"])
    check(film.sounds[-2:] == ["5", "1"], f"the server was asked for each (asked for {film.sounds})")
    film.refused = {"5"}
    phone.command("track", audio["Hebrew"])
    state = phone.wait("a sound that does not open gives way to the one before",
                       lambda s: s["status"] == "paused" and s["tracks"]["audio_on"] == audio["English"]
                       and not s["tracks"]["pending"] and s["tracks"]["problem"], 90)
    print(f"     {state['tracks']['problem']}", flush=True)
    film.refused = set()
    before = phone.ask("/v1/state")[1]
    after = phone.command("track", "0" * 16)
    check((after["tracks"], after["status"]) == (before["tracks"], "paused"), "a track of another film changes nothing")
    phone.command("track", subtitles["Off"])
    phone.wait("the subtitles are off", lambda s: s["tracks"]["subtitles_on"] == subtitles["Off"])
    phone.command("play")
    phone.wait("the film plays on", lambda s: s["status"] == "playing")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--phone", required=True, help="the program okp-remote-check")
    parser.add_argument("--app-port", type=int, required=True)
    parser.add_argument("--server-port", type=int, required=True)
    parser.add_argument("--code-file", type=Path, required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--film", choices=["hevc", "h264", "hdr10"], default="hevc")
    parser.add_argument("--slow", type=float, default=0)
    parser.add_argument("--text-delay", type=float, default=0, help="seconds until the server has the subtitles")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder, \
            ThreadingHTTPServer(("127.0.0.1", args.server_port), Jellyfin) as server:
        server.film = Server(args.ffmpeg, Path(folder), args.film, args.slow)
        server.text_delay = args.text_delay
        print("ready", flush=True)
        server.fixture = (fake.movie(SECONDS), {}, b"", b"")
        server.stopped, server.sheets, server.subtitle_requests = 0, 0, []
        Thread(target=server.serve_forever, daemon=True).start()
        flow(Phone(args.phone, args.app_port), args.code_file, server)
        print("PASSED", flush=True)
        server.film.stop()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
