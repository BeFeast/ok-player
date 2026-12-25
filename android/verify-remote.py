#!/usr/bin/env python3
"""Drive the app on an Android TV emulator as a phone would, against a synthetic Jellyfin.

Usage: verify-remote.py --phone PROGRAM --serial emulator-5554 --app APK --test APK [--pictures DIR]

Build both packages with `build.sh debug`. PROGRAM is the test phone, rust/target/debug/okp-remote-check
after `cargo build -p okp-remote-check` in rust/. The steps in tvtest/ press the TV remote's buttons
and this script plays the phone. All connections stay on loopback, through adb. It installs the
app afresh, gives it a permission and reboots the emulator, so it refuses a real TV.
"""
import argparse
import base64
import importlib.util
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import re
import socket
import ssl
import statistics
import subprocess
import sys
import tempfile
from threading import Thread
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("tv", ROOT / "tvos/verify-remote.py")
tv = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(tv)
APP = "com.befeast.okplayer.tv"
TEST = "com.befeast.okplayer.tvtest"
PLAYER_PORT = 44650
LETTERS = "[BCDFGHJKLMNPQRSTVWXZ]{6}"
JELLYFIN_TOKEN = f"jellyfin-{uuid.uuid4().hex}"
check = tv.check


class Jellyfin(tv.Jellyfin):
    def reply(self, body, *kind, **more):
        if isinstance(body, dict) and "AccessToken" in body:
            body = {**body, "AccessToken": JELLYFIN_TOKEN}
        super().reply(body, *kind, **more)

    def do_GET(self):
        self.server.devices.add(self.headers.get("Authorization", ""))
        # What a saved sign-in is checked against.
        if self.path == "/System/Info/Public":
            self.reply({"Id": "a609c45521834c4792f30218c99c56e5"})
        elif self.path == "/Users/Me":
            self.reply({"Name": "Viewer", "Id": "367d08cda7cd4011b0aa63b0c2958c27"})
        else:
            super().do_GET()


class Film(tv.Server):
    """A small film, which the emulator's processor decodes. The TV gets its HEVC picture as it is.
    The playlist names a text subtitle, which the app has no use for yet.
    With `mislabelled` the server's library calls the sound AAC, and it is AC-3, which no
    emulator plays: Media3 then shows the picture without a sound and without an error."""

    def __init__(self, ffmpeg, folder, mislabelled=False):
        folder.mkdir()
        self.mislabelled = mislabelled
        self.broken = False
        super().__init__(ffmpeg, folder, "hevc", 0)

    def make(self):
        self.rate = 2_000_000
        tv.run(self.ffmpeg, "-f", "lavfi", "-i", f"testsrc2=s=640x360:r=24:d={tv.SECONDS}",
               "-f", "lavfi", "-i", f"sine=frequency=440:sample_rate=48000:duration={tv.SECONDS}",
               "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
               "-x265-params", "log-level=error:keyint=48:min-keyint=48:scenecut=0:open-gop=0:repeat-headers=1",
               "-c:a", "ac3", "-ac", "2", self.source)

    def streams(self):
        return [
            {"Type": "Video", "Index": 0, "Codec": "hevc", "Profile": "Main", "PixelFormat": "yuv420p", "BitDepth": 8,
             "Level": 63, "Width": 640, "Height": 360, "BitRate": self.rate, "RealFrameRate": 24, "VideoRangeType": "SDR"},
            {"Type": "Audio", "Index": 1, "Codec": "aac", "Channels": 2},
        ]

    def master(self, query, raw):
        text = super().master(query, raw).replace("hvc1.2.4.L120.B0", "hvc1.1.6.L63.B0").replace("1920x1080", "640x360")
        if self.mislabelled:
            return text.replace("mp4a.40.2", "ac-3") if self.copies(query) else text
        # Jellyfin lists a text subtitle of the film like this.
        subtitle = ('#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",DEFAULT=YES,FORCED=NO,AUTOSELECT=YES,'
                    f'URI="{tv.fake.hover.EDITION}/Subtitles/2/subtitles.m3u8?SegmentLength=30",LANGUAGE="eng"\n')
        return text.replace("#EXTM3U\n", "#EXTM3U\n" + subtitle, 1).replace(",FRAME-RATE=24", ',FRAME-RATE=24,SUBTITLES="subs"')

    def segment(self, number, query):
        if self.broken:
            raise OSError("the server has lost the film")
        return super().segment(number, query)

    def start(self, number, copy, ext, query):
        super().start(number, copy, ext, {**query, "AudioCodec": "ac3"} if copy and self.mislabelled else query)


class Emulator:
    def __init__(self, adb, serial, server_port):
        self.adb, self.server_port, self.port = [adb, "-s", serial], server_port, None
        self.logs = ""
        # What nobody may find in the TV's log.
        self.secrets = [("the film's title", "Last Local"), ("the film's id", tv.MOVIE),
                        ("the server's address", f"127.0.0.1:{server_port}"), ("the Jellyfin token", JELLYFIN_TOKEN)]

    def run(self, *command, check=True):
        done = subprocess.run([*self.adb, *command], text=True, errors="replace", capture_output=True)
        if check and done.returncode:
            raise SystemExit(f"FAIL adb {command[0]}: {done.stdout}{done.stderr}")
        return done.stdout

    def connect(self):
        self.run("reverse", f"tcp:{self.server_port}", f"tcp:{self.server_port}")
        self.port = int(self.run("forward", f"tcp:{self.port or 0}", f"tcp:{PLAYER_PORT}") or self.port)

    def settle(self):
        """A TV image that has just started is so busy that Android gives up on its own launcher."""
        end = time.monotonic() + 240
        while (load := float(self.run("shell", "cat", "/proc/loadavg").split()[0])) > 3 and time.monotonic() < end:
            time.sleep(3)
        print(f"     the emulator's load is {load}", flush=True)

    def sdk(self):
        return int(self.run("shell", "getprop", "ro.build.version.sdk"))

    def roomy_logs(self):
        """Large enough for one part of the flow."""
        self.run("logcat", "-G", "16M")

    def look_for_secrets(self, part):
        """After every part, because the log forgets and a restart empties it."""
        new = self.run("logcat", "-d")
        self.logs += new
        for what, secret in self.secrets:
            found = re.compile(rf"(?<![\w.]){re.escape(secret)}(?![\w.])")
            # The steps are told the address and look for the title, and their tool prints both.
            lines = [line for line in new.splitlines()
                     if found.search(line) and TEST not in line and not re.search(r" Ui(Device|Object2): ", line)]
            if lines:
                raise SystemExit(f"FAIL {what} is in the log {part}" + "".join(f"\n     {line}" for line in lines[:5]))
        print(f"ok   none of {len(self.secrets)} secrets is in the log {part}", flush=True)

    def stays_on(self):
        """Whether a window keeps the TV from going to sleep."""
        return bool(re.search(r"SCREEN_BRIGHT_WAKE_LOCK\s+'WindowManager", self.run("shell", "dumpsys", "power")))

    def key(self, name):
        self.run("shell", "input", "keyevent", f"KEYCODE_{name}")

    def front(self):
        """As a person opens it from the launcher."""
        self.run("shell", "am", "start", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.LEANBACK_LAUNCHER",
                 "-n", f"{APP}/.MainActivity")

    def player(self):
        """The threads of the app's player and of its decoders. They end with them, unlike the few
        that Media3 and Android keep for the next one."""
        pid = self.run("shell", "pidof", APP).strip()
        return sorted(set(re.findall(r"ExoPlayer:(?!Frame)\S+|MediaCodec_loop", self.run("shell", "ps", "-T", "-p", pid))))

    def private(self, *command):
        """In the app's own folder, which only a debug package opens."""
        return self.run("shell", "run-as", APP, *command)

    def identity(self):
        """The certificate and key of this player: what is in the file, and which file it is."""
        file = "no_backup/remote/identity.json"
        kept = json.loads(self.private("cat", file))
        self.secrets += [secret for secret in [("the key of the TV's certificate", kept["key"])] if secret not in self.secrets]
        # No spaces in the format: adb joins the words again, and the shell on the TV would split it.
        return kept, self.private("stat", "-c", "%a,%U,%i,%Y", file).strip().split(",")

    def why_awake(self):
        lines = (self.run("shell", "dumpsys", "power") + self.run("shell", "dumpsys", "window")).splitlines()
        return "\n".join(line for line in lines if re.search("WAKE_LOCK|mWakefulness=|mHoldScreen|KEEP_SCREEN_ON|mCurrentFocus", line))

    def reboot(self):
        before = self.run("shell", "cat", "/proc/sys/kernel/random/boot_id")
        # A normal shutdown, as a person restarts a TV. `adb reboot` skips it, and Android 14
        # then forgets a permission given in the last half hour. The image of Android 10 does
        # not start again after a normal one. Both end the connection, an error for adb.
        modern = self.sdk() >= 34
        subprocess.run([*self.adb, *(["shell", "svc", "power", "reboot"] if modern else ["reboot"])], capture_output=True)
        end = time.monotonic() + 240
        while time.monotonic() < end:
            time.sleep(1)
            state = subprocess.run([*self.adb, "shell", "getprop sys.boot_completed; cat /proc/sys/kernel/random/boot_id"],
                                   text=True, capture_output=True).stdout.split()
            if len(state) == 2 and state[0] == "1" and state[1] != before.strip():
                self.roomy_logs()
                return self.connect()
        raise SystemExit("FAIL the emulator does not come back")

    def step(self, test, /, **arguments):
        return Step(self, test, arguments)


class Step:
    """One test of TvSteps while it runs."""

    def __init__(self, emulator, name, arguments):
        self.name, self.output = name, ""
        extra = [part for key, value in arguments.items() for part in ("-e", key, value)]
        self.process = subprocess.Popen(
            [*emulator.adb, "shell", "am", "instrument", "-w", "-r", "-e", "class", f"{TEST}.TvSteps#{name}", *extra,
             f"{TEST}/androidx.test.runner.AndroidJUnitRunner"],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def told(self, key):
        for line in self.process.stdout:
            self.output += line
            if match := re.match(rf"INSTRUMENTATION_STATUS: {key}=(\w+)", line):
                return match[1]
        raise SystemExit(f"FAIL {self.name}\n{self.output}")

    def done(self):
        self.output += self.process.stdout.read()
        self.process.wait()
        if "OK (1 test)" not in self.output:
            raise SystemExit(f"FAIL {self.name}\n{self.output}")
        print(f"ok   on the TV: {self.name}", flush=True)


def listens(phone):
    try:
        return phone.ask("/v1/info")[0] == 200
    except (OSError, ValueError):
        return False


def wait_until(what, done, seconds=30, why=lambda: ""):
    end = time.monotonic() + seconds
    while not done():
        if time.monotonic() > end:
            raise SystemExit(f"FAIL {what}\n{why()}")
        time.sleep(0.3)
    print(f"ok   {what}", flush=True)


def ask_for_code(phone):
    check(phone.run("pair", name="Test iPhone").get("status") == 202, "the TV is asked for a code")


def key_of(phone):
    """What the phone signs with, in the ways a log could show it."""
    key = json.loads(phone.keep.read_text())["record"]["key"]
    raw = base64.urlsafe_b64decode(key + "=" * (-len(key) % 4))
    return [("a phone's key", key), ("a phone's key as the TV stores it", raw.hex())]


def pair(phone, emulator):
    ask_for_code(phone)
    step = emulator.step("readTheCode")
    code = step.told("code")
    check(re.fullmatch(LETTERS, code), "the code is six letters")
    emulator.secrets += [("a pairing code", code), ("a pairing code as shown", f"{code[:3]} {code[3:]}")]
    paired = phone.run("code", code=code)
    check(paired["ok"], f"the code from the screen pairs the phone ({paired.get('error', 'yes')})")
    emulator.secrets += key_of(phone)
    step.done()
    check(phone.ask("/v1/state")[0] == 200, "a signed request is accepted")
    status, reply = phone.ask("/v1/state", signature="bearer")
    check((status, reply["error"]["code"]) == (401, "unpaired"), "the bare key is not")


def median(times):
    return f"{statistics.median(times) * 1000:.0f} ms (of {len(times)}, up to {max(times) * 1000:.0f})"


def timed(what):
    start = time.monotonic()
    what()
    return time.monotonic() - start


def handshake(port):
    """Of TLS alone, on a connection that is open already."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname, context.verify_mode = False, ssl.CERT_NONE
    with socket.create_connection(("127.0.0.1", port), timeout=10) as plain:
        start = time.monotonic()
        with context.wrap_socket(plain, server_hostname="okplayer.local"):
            return time.monotonic() - start


def how_fast(phone, port, version):
    phone.ask("/v1/state")
    if version == 2:
        print(f"TIME TLS handshake {median([handshake(port) for _ in range(20)])}", flush=True)
    times = [timed(lambda: phone.ask("/v1/state")) for _ in range(20)]
    print(f"TIME signed request of version {version} {median(times)}", flush=True)
    plain = [timed(lambda: phone.ask("/v1/info", channel="plain", signature="none")) for _ in range(20)]
    print(f"TIME unsigned request without TLS {median(plain)}", flush=True)


def has_its_own_identity(emulator):
    """Nobody else can read it, and Android backs up neither the file nor the app."""
    kept, (mode, owner, *_) = identity = emulator.identity()
    check(set(kept) == {"cert", "key"}, "the TV has one certificate and its key")
    check(mode == "600" and owner == emulator.private("id", "-un").strip(), f"only the app reads them ({mode} {owner})")
    folder = emulator.private("stat", "-c", "%a", "no_backup/remote").strip()
    check(folder[-2:] == "00", f"nor their folder ({folder})")
    flags = re.search(r"\bflags=\[(.*?)\]", emulator.run("shell", "dumpsys", "package", APP))[1]
    check("ALLOW_BACKUP" not in flags, "and Android does not back the app up")
    return identity


def plays(phone, what, film, start="beginning", reached=0.5):
    phone.play(film, start)

    def playing(state):
        # Shown to the user for a while only, so the last state of a failure would not have it.
        if state["message"]:
            raise SystemExit(f"FAIL {what}: {state['message']}")
        return state["status"] == "playing" and state["position"] >= reached and state["duration"]
    return phone.wait(what, playing, 60)


def first_use(phone, emulator, server):
    step = emulator.step("signInAndTurnOn", server=f"http://127.0.0.1:{server.server_port}")
    step.told("okp")
    check(not listens(phone), "nothing listens before the switch is on")
    print(f"     Android's screen for the permission: {step.told('settings')}", flush=True)
    step.done()
    check(any('Device="Android TV"' in device for device in server.devices), "Jellyfin knows it as an Android TV")
    wait_until("the closed app answers", lambda: listens(phone))
    info = phone.ask("/v1/info")[1]
    check(info["platform"] == "androidtv", "the player is an Android TV")
    check(info["capabilities"] == ["browse", "search", "play", "transport"], "it lists only what it can do")
    check("addresses" not in info and phone.ask("/v1/browse")[0] == 401, "a stranger learns nothing more")
    check(phone.ask("/v1/play", {"id": str(uuid.uuid4()), "item": "x", "start": "resume"})[0] == 401,
          "a stranger cannot play")


def without_permission(phone, emulator):
    ask_for_code(phone)
    time.sleep(1)
    check(phone.run("code", code="BBBBBB").get("status") == 410, "a closed app that may not open ends the pairing at once")
    step = emulator.step("openTheApp")
    step.told("okp")
    step.done()
    pair(phone, emulator)
    emulator.step("closeTheApp").done()
    films = phone.ask("/v1/browse?node=jellyfin.movies")[1]["items"]
    film = next(item["id"] for item in films if item["title"] == "Last Local")
    phone.ask("/v1/play", {"id": str(uuid.uuid4()), "item": film, "start": "resume"})
    state = phone.wait("the phone is told why nothing plays", lambda s: s["message"], 10)
    check("may not open by itself" in state["message"] and state["status"] != "playing", state["message"])
    emulator.step("nothingOpened").done()
    return film


def with_permission(phone, emulator, server, film):
    # What a person does in Settings → Display over other apps.
    emulator.run("shell", "appops", "set", APP, "SYSTEM_ALERT_WINDOW", "allow")
    state = plays(phone, "a choice opens the closed app and plays from its resume point", film, "resume", 29)
    check(state["item"]["title"] == "Last Local" and abs(state["duration"] - tv.SECONDS) < 2, "Now Playing names it")
    check((server.film.starts, server.film.encodes) == (1, 0),
          f"the server copied it and began once, at the resume point ({server.film.starts}, {server.film.encodes})")
    now = phone.ask("/v1/state")[1]["position"]
    phone.wait("the picture moves", lambda s: s["position"] > now + 2)
    check(phone.command("pause")["status"] == "paused", "pause")
    emulator.step("seeTheVideo", name="5-opened-by-phone").done()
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
    wait_until("both streams were given back to the server", lambda: server.stopped >= 2, 5)
    plays(phone, "it plays once more", film)
    check(server.film.encodes == 0, "from the beginning it is a copy too")
    emulator.step("leaveTheVideo").done()
    phone.wait("Back on the TV stops it for the phone too", lambda s: s["status"] == "idle", 3)
    emulator.step("closeTheApp").done()
    second = tv.Phone(phone.program, emulator.port, phone.keep.with_name("second.json"))
    pair(second, emulator)
    emulator.step("closeTheApp").done()


def after_a_kill(phone, emulator):
    """Android starts the service of a killed app again, and from Android 12 may refuse it the foreground."""
    if emulator.sdk() < 31:
        return
    time.sleep(12)  # An app that was on the screen a moment ago has more rights.
    emulator.run("shell", "run-as", APP, "kill", "-9", emulator.run("shell", "pidof", APP).strip())
    time.sleep(15)
    log = emulator.run("logcat", "-d")
    crash = re.search(rf"AndroidRuntime: Process: {re.escape(APP)}, .*\n.*", log)
    check(not crash, "a killed app comes back without a crash" + (f"\n{crash[0]}" if crash else ""))
    print(f"     its service {'answers' if listens(phone) else 'was not allowed back'}", flush=True)
    step = emulator.step("openTheApp")
    step.told("okp")
    step.done()
    wait_until("it answers once the app is open", lambda: listens(phone))
    emulator.step("closeTheApp").done()


def after_a_failure(phone, emulator, server, film):
    plays(phone, "a film plays before the server loses it", film)
    wait_until("the TV stays on while it plays", emulator.stays_on, 5, emulator.why_awake)
    phone.command("pause")
    wait_until("and may sleep while it is paused", lambda: not emulator.stays_on(), 5, emulator.why_awake)
    phone.command("play")
    wait_until("and stays on again", emulator.stays_on, 5, emulator.why_awake)
    server.film.broken = True
    phone.command("seek", 100)
    phone.wait("a film that the server lost ends with a message", lambda s: s["status"] == "error" and s["message"], 90)
    wait_until("the TV may sleep then too", lambda: not emulator.stays_on(), 5, emulator.why_awake)
    server.film.broken = False
    emulator.step("tryAgain").done()
    state = phone.wait("Try again plays", lambda s: s["status"] == "playing" and s["position"] > 0, 60)
    check(99 <= state["position"] < 115, f"from where the film was going (at {state['position']:.1f})")
    phone.command("stop")
    emulator.step("closeTheApp").done()


def left_behind(phone, emulator, server, how, leave):
    """The app leaves the screen while a film is open."""
    check(emulator.player(), f"a film has a player before {how}: {emulator.player()}")
    stopped = server.stopped
    leave()
    wait_until(f"{how} gives the stream back to the server", lambda: server.stopped > stopped, 10)
    wait_until(f"{how} gives the decoder back", lambda: not emulator.player(), 10, lambda: str(emulator.player()))
    state = phone.ask("/v1/state")[1]
    check(state["item"] and (state["status"], state["item"]["title"]) == ("paused", "Last Local"),
          f"the phone sees the film as paused ({state['status']})")
    time.sleep(3)
    check(phone.ask("/v1/state")[1]["position"] == state["position"], f"and it does not play on (at {state['position']:.1f})")
    return state["position"]


def comes_back_paused(phone, emulator, place):
    wait_until("the film is open again", emulator.player, 20)
    state = phone.wait("and paused", lambda s: s["status"] == "paused", 30)
    time.sleep(2)
    later = phone.ask("/v1/state")[1]
    check(later["status"] == "paused" and abs(later["position"] - place) < 1.5 and abs(state["position"] - place) < 1.5,
          f"at the same place ({later['position']:.1f} for {place:.1f})")


def while_the_app_is_away(phone, emulator, server, film):
    plays(phone, "a film plays before the TV sleeps", film)
    phone.command("seek", 70)
    phone.command("pause")
    phone.wait("paused at another place", lambda s: s["status"] == "paused" and abs(s["position"] - 70) < 3)
    place = left_behind(phone, emulator, server, "sleep", lambda: emulator.key("SLEEP"))
    check(abs(place - 70) < 3, f"the place is kept ({place:.1f})")
    check(abs(phone.command("skip", -10)["position"] - (place - 10)) < 0.1, "the phone moves the kept place")
    emulator.key("WAKEUP")
    time.sleep(2)
    if APP not in emulator.run("shell", "dumpsys", "window", "displays").split("mFocusedApp", 1)[-1].splitlines()[0]:
        print("     this TV wakes up on its home screen", flush=True)
        emulator.front()
    comes_back_paused(phone, emulator, place - 10)
    emulator.step("seeTheVideo", name="5-after-sleep").done()
    phone.command("play")
    phone.wait("play goes on from there", lambda s: s["status"] == "playing" and place - 9.5 < s["position"] < place + 10)

    place = left_behind(phone, emulator, server, "Home", lambda: emulator.key("HOME"))
    emulator.step("nothingOpened").done()
    emulator.front()
    comes_back_paused(phone, emulator, place)

    place = left_behind(phone, emulator, server, "Home on a paused film", lambda: emulator.key("HOME"))
    phone.command("play")
    phone.wait("play on the phone brings the app back and plays", lambda s: s["status"] == "playing" and
               place + 0.5 < s["position"] < place + 15, 30)
    emulator.step("seeTheVideo", name="5-played-by-phone").done()

    place = left_behind(phone, emulator, server, "Home once more", lambda: emulator.key("HOME"))
    emulator.run("shell", "appops", "set", APP, "SYSTEM_ALERT_WINDOW", "deny")
    phone.command("play")
    state = phone.wait("without the permission the phone is told", lambda s: s["message"], 5)
    check("may not open by itself" in state["message"], state["message"])
    phone.wait("and then sees the film paused again", lambda s: s["status"] == "paused" and s["position"] == place, 15)
    emulator.step("nothingOpened").done()
    emulator.run("shell", "appops", "set", APP, "SYSTEM_ALERT_WINDOW", "allow")
    phone.play(film, "beginning")
    phone.wait("a choice replaces the film left behind", lambda s: s["status"] == "playing" and 0.5 < s["position"] < 15, 30)
    left_behind(phone, emulator, server, "Home the last time", lambda: emulator.key("HOME"))
    check(phone.command("stop")["status"] == "idle", "stop forgets the film left behind")
    emulator.front()
    time.sleep(3)
    check(phone.ask("/v1/state")[1]["status"] == "idle" and not emulator.player(), "it does not come back")
    check(server.film.encodes == 0, "every time as a copy")
    emulator.step("closeTheApp").done()


def with_a_copy_that_fails(phone, emulator, server, film):
    good, server.film = server.film, server.mislabelled
    plays(phone, "a copy whose sound this TV cannot play is replaced at the same place", film, "resume", 29)
    phone.command("pause")
    # Media3 may already give up on the playlist, before the server has copied anything.
    check((server.film.asked, server.film.encodes) == (["h264,hevc", "h264"], 1),
          f"by one encoded film ({server.film.asked}, {server.film.encodes})")
    check(phone.ask("/v1/state")[1]["position"] < 60, "and not from another place")
    emulator.step("seeTheVideo", name="5-encoded-instead").done()
    server.film.broken = True
    phone.command("seek", 90)
    phone.wait("an encoded film that the server lost ends with a message", lambda s: s["status"] == "error" and s["message"], 90)
    server.film.broken = False
    emulator.step("tryAgain").done()
    state = phone.wait("Try again plays", lambda s: s["status"] == "playing" and s["position"] > 0, 60)
    check(89 <= state["position"] < 105, f"from where it was going too (at {state['position']:.1f})")
    phone.command("stop")
    server.film = good
    emulator.step("closeTheApp").done()


def after_reboot(phone, emulator, server, film):
    emulator.reboot()
    check("allow" in emulator.run("shell", "appops", "get", APP, "SYSTEM_ALERT_WINDOW"), "the permission is still there")
    wait_until("after a reboot it answers without anybody opening it", lambda: listens(phone), 90)
    wait_until("it signs in by itself", lambda: phone.ask("/v1/browse?node=jellyfin.movies")[0] == 200, 60)
    emulator.settle()
    emulator.step("nothingOpened").done()
    plays(phone, "a choice after the reboot plays", film)
    check(server.film.encodes == 0, "as a copy")
    phone.command("pause")
    emulator.step("seeTheVideo", name="6-after-reboot").done()
    phone.command("stop")


def serve(args, server, folder):
    server.film = Film(args.ffmpeg, folder / "film")
    server.mislabelled = Film(args.ffmpeg, folder / "mislabelled", mislabelled=True)
    server.fixture = (tv.fake.movie(tv.SECONDS), {}, b"", b"")
    server.stopped, server.sheets, server.subtitle_requests, server.devices = 0, 0, [], set()
    Thread(target=server.serve_forever, daemon=True).start()


def prepare(args, server, app):
    """A fresh app on an emulator that has calmed down."""
    emulator = Emulator(args.adb, args.serial, server.server_port)
    emulator.run("wait-for-device")
    subprocess.run([*emulator.adb, "uninstall", APP], capture_output=True)
    emulator.run("install", "-r", str(app))
    emulator.run("install", "-r", "-t", str(args.test))
    # It updates itself and other apps after every start.
    subprocess.run([*emulator.adb, "shell", "pm", "disable-user", "--user", "0", "com.android.vending"],
                   capture_output=True)
    emulator.settle()
    emulator.roomy_logs()
    emulator.connect()
    return emulator


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--phone", required=True, help="the program okp-remote-check")
    parser.add_argument("--serial", required=True)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--test", type=Path, required=True)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--shipped", action="store_true",
                        help="a release package on an image that runs ARM code: it keeps no sign-in at a server on "
                             "loopback, so the reboot and the kill are left out")
    parser.add_argument("--pictures", type=Path, help="save the screenshots here")
    args = parser.parse_args()
    if not args.serial.startswith("emulator-"):
        parser.error("only an emulator: this replaces the app and reboots")
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Jellyfin) as server:
        serve(args, server, Path(folder))
        emulator = prepare(args, server, args.app)
        phone = tv.Phone(args.phone, emulator.port, Path(folder) / "phone.json")
        try:
            first_use(phone, emulator, server)
            emulator.look_for_secrets("after the sign-in")
            film = without_permission(phone, emulator)
            emulator.look_for_secrets("after a pairing")
            how_fast(phone, emulator.port, 2)
            if not args.shipped:
                identity = has_its_own_identity(emulator)
                after_a_kill(phone, emulator)
                check(emulator.identity() == identity, "the certificate was not written again after the kill")
                emulator.look_for_secrets("after a kill")
            with_permission(phone, emulator, server, film)
            emulator.look_for_secrets("after films and a second pairing")
            after_a_failure(phone, emulator, server, film)
            emulator.look_for_secrets("after a failure")
            while_the_app_is_away(phone, emulator, server, film)
            emulator.look_for_secrets("after sleep and Home")
            with_a_copy_that_fails(phone, emulator, server, film)
            emulator.look_for_secrets("after an encoded film")
            if not args.shipped:
                after_reboot(phone, emulator, server, film)
                check(emulator.identity() == identity, "nor after the reboot")
                emulator.look_for_secrets("after the reboot")
            emulator.step("turnOff").done()
            check(not listens(phone), "nothing listens once the switch is off")
            check("RemoteService" not in emulator.run("shell", "dumpsys", "activity", "services", APP),
                  "and its service is gone")
            emulator.look_for_secrets("at the end")
            print("PASSED", flush=True)
        finally:
            if args.pictures:
                args.pictures.mkdir(parents=True, exist_ok=True)
                subprocess.run([*emulator.adb, "pull", f"/sdcard/Android/data/{TEST}/files/.", str(args.pictures)],
                               capture_output=True)
                (args.pictures / "logcat.txt").write_text(emulator.logs + emulator.run("logcat", "-d"))
        server.film.stop()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
