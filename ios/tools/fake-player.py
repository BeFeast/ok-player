#!/usr/bin/env python3
"""A pretend OK Player for working on the phone app without a real player.

Implements docs/remote-protocol.md, version 1, with made-up films, series and
videos. Python 3 standard library only.

    python3 tools/fake-player.py                        loopback only
    python3 tools/fake-player.py --advertise            and Bonjour on this Mac only
    python3 tools/fake-player.py --bind 0.0.0.0 --advertise   the whole network

The pairing code is printed. Without --keep every restart forgets the paired phones.
"""
import argparse
import base64
import hashlib
import hmac
import ipaddress
import json
import math
import re
import secrets
import signal
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REQUEST_LIMIT = 64 * 1024
PAGE = 18
WINDOW = 30  # seconds a signature may be off, either way
SIGNATURE = re.compile(r"(?i:OKPlayer) ([\w-]{1,64})\.([\w-]{1,64})\.(\d{1,18})\.([\w-]{16,64})\.([\w-]{1,64})", re.ASCII)
OVERLAY = ipaddress.ip_network("100.64.0.0/10")
PRIVATE = [ipaddress.ip_network(text) for text in
           ("127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16")] + [OVERLAY]

FILMS = [
    ("The Paper Lighthouse", 2019, 6420), ("Northbound", 2021, 7260), ("A Quiet Orbit", 2023, 8100),
    ("Salt and Copper", 2016, 5940), ("The Last Tram Home", 2018, 6660), ("Glass Harbour", 2020, 7020),
    ("Seven Winters", 2014, 8640), ("Paint the River", 2022, 6180), ("Small Hours", 2017, 5520),
    ("The Clockmaker’s Garden", 2015, 7380), ("Velvet Static", 2024, 6840), ("Long Way to Ember", 2013, 9120),
    ("Under a Tin Roof", 2012, 5760), ("The Understudy", 2025, 6300), ("Marble Weather", 2011, 6960),
    ("Fox on the Ice", 2019, 5400), ("Harvest Moon Motel", 2010, 7140), ("Kites over Arden", 2020, 6060),
    ("The Borrowed Map", 2023, 7500), ("Low Tide", 2018, 5820), ("Echo Street", 2016, 6720),
    ("Midsummer Engine", 2022, 7680), ("An Ordinary Comet", 2021, 6540), ("The Orchard Keeper", 2009, 8220),
]
SHOWS = [("Harbour Lights", 3), ("The Night Desk", 2), ("Cold Kitchen", 4), ("Wren & Daughters", 1),
         ("Signal Hill", 2), ("The Cartographers", 3), ("Dust Season", 1), ("Room for Two", 5)]
EPISODES = ["Arrivals", "The Blue Door", "What the Tide Left", "Old Friends", "A Spare Key", "Lights Out", "Homecoming"]
VIDEOS = [
    ("I restored a 1960s desk lamp", "Workbench Stories", 1145), ("Bread that never fails", "Slow Kitchen", 742),
    ("Why old maps look strange", "Paper Compass", 1310), ("A week in a mountain hut", "Outbound", 2215),
    ("Building a tiny synth from scratch, part 4: the filter", "Voltage & Wood", 1984),
    ("The quietest train in the world", "Rail Notes", 968), ("Learning to draw hands", "Pencil First", 1533),
    ("How a lighthouse lens works", "Paper Compass", 889), ("One pan, five dinners", "Slow Kitchen", 1207),
    ("Sharpening a hand plane", "Workbench Stories", 655), ("Night sky from the desert", "Outbound", 3605),
    ("Fixing a noisy fan in ten minutes", "Workbench Stories", 611),
]


class Refused(Exception):
    def __init__(self, status, code, message, **extra):
        super().__init__(message)
        self.status, self.body = status, {"error": {"code": code, "message": message, **extra}}


# ---------------------------------------------------------------- pictures

DC_BITS = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0]


def dc_codes():
    codes, code, symbol = {}, 0, 0
    for length, count in enumerate(DC_BITS, 1):
        for _ in range(count):
            codes[symbol] = (code, length)
            code, symbol = code + 1, symbol + 1
        code <<= 1
    return codes


def jpeg(columns, rows, colour):
    """A baseline JPEG of flat 8x8 blocks; colour(x, y) in 0..1 gives (r, g, b)."""
    codes, bits, count, out, last = dc_codes(), 0, 0, bytearray(), [0, 0, 0]

    def put(value, length):
        nonlocal bits, count
        bits, count = (bits << length) | value, count + length
        while count >= 8:
            byte = (bits >> (count - 8)) & 0xFF
            out.append(byte)
            if byte == 0xFF:
                out.append(0)
            count -= 8
            bits &= (1 << count) - 1

    for row in range(rows):
        for column in range(columns):
            r, g, b = colour((column + .5) / columns, (row + .5) / rows)
            planes = (0.299 * r + 0.587 * g + 0.114 * b - 128,
                      -0.1687 * r - 0.3313 * g + 0.5 * b, 0.5 * r - 0.4187 * g - 0.0813 * b)
            for index, value in enumerate(planes):
                level = max(-255, min(255, round(value * 2)))  # DC is 8 * mean, the table below divides by 4
                step, last[index] = level - last[index], level
                size = abs(step).bit_length()
                put(*codes[size])
                if size:
                    put(step if step > 0 else step + (1 << size) - 1, size)
                put(0, 1)  # end of block, the only AC symbol
    if count:
        put((1 << (8 - count)) - 1, 8 - count)

    def segment(marker, body):
        return struct.pack(">BBH", 0xFF, marker, len(body) + 2) + body

    frame = struct.pack(">BHHB", 8, rows * 8, columns * 8, 3) + bytes([1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0])
    return (b"\xff\xd8" + segment(0xDB, bytes([0]) + bytes([4] * 64)) + segment(0xC0, frame)
            + segment(0xC4, bytes([0x00]) + bytes(DC_BITS) + bytes(range(12)))
            + segment(0xC4, bytes([0x10, 1] + [0] * 15 + [0]))
            + segment(0xDA, bytes([3, 1, 0, 2, 0, 3, 0, 0, 63, 0])) + bytes(out) + b"\xff\xd9")


def picture(name, wide):
    seed = hashlib.sha256(name.encode()).digest()

    def tone(hue, light):
        return [255 * light * (0.55 + 0.45 * math.cos(2 * math.pi * (hue + shift))) for shift in (0, 1 / 3, 2 / 3)]

    hue = seed[0] / 255
    sky, low, sun = tone(hue, .55), tone(hue + .12, .95), tone(hue + .5, 1)
    cx, cy, size = .25 + seed[1] / 512, .25 + seed[2] / 1024, .10 + seed[3] / 2550
    ratio = 16 / 9 if wide else 2 / 3

    def colour(x, y):
        if math.hypot((x - cx) * ratio, y - cy) < size:
            return sun
        for index in range(3):
            ridge = .62 + index * .13 + .05 * math.sin(x * (5 + seed[4 + index] / 40) + seed[7 + index])
            if y > ridge and (index == 2 or y < ridge + .13):
                return [part * (.55 - index * .17) for part in low]
        return [a + (b - a) * y for a, b in zip(sky, low)]

    return jpeg(*((80, 45) if wide else (60, 90)), colour)


# ----------------------------------------------------------------- library

class Library:
    def __init__(self, options):
        self.options = options
        self.videos, self.pictures = {}, {}
        self.films = [self.video("film", title, str(year), length, seed=title) for title, year, length in FILMS]
        self.clips = [self.video("clip", title, channel, length, seed=title, wide=True) for title, channel, length in VIDEOS]
        if options.https_artwork:
            for clip in self.clips:
                clip["artwork"] = options.https_artwork
        self.films[1]["progress"], self.films[4]["progress"] = .42, .77
        self.clips[2]["progress"] = .3
        self.queue = {}
        for show, seasons in SHOWS:
            for season in range(1, seasons + 1):
                episodes = [self.video("episode", f"{number}. {title}", f"{show}, season {season}", 2400 + 97 * number,
                                       seed=f"{show}{season}{title}", wide=True, key=f"{show}/{season}/{number}")
                            for number, title in enumerate(EPISODES, 1)]
                for index, episode in enumerate(episodes):
                    self.queue[episode["id"]] = (episodes, index)
        self.resumed = self.queue[self.identify("episode", "Harbour Lights/1/3")][0][2]
        self.resumed["progress"] = .55
        for index, clip in enumerate(self.clips):
            self.queue[clip["id"]] = (self.clips, index)

    @staticmethod
    def identify(kind, key):
        return f"{kind}.{hashlib.sha256(key.encode()).hexdigest()[:20]}"

    def art(self, seed, wide=False):
        name = hashlib.sha256(seed.encode()).hexdigest()[:20]
        self.pictures[name] = (seed, wide)
        return f"/v1/artwork?id={name}"

    def video(self, kind, title, subtitle, length, seed, wide=False, key=None):
        item = {"id": self.identify(kind, key or title), "type": "video", "title": title, "subtitle": subtitle,
                "duration": float(length), "artwork": self.art(seed, wide)}
        self.videos[item["id"]] = item
        return item

    @staticmethod
    def folder(node, title, source, **more):
        return {"id": node, "type": "folder", "source": source, "title": title, **more}

    def shows(self):
        return [self.folder(f"show:{i}", title, "jellyfin", subtitle=f"{n} season" + ("s" if n > 1 else ""), artwork=self.art(title))
                for i, (title, n) in enumerate(SHOWS)]

    def browse(self, node):
        """(title, layout, items) of one folder."""
        if node is None:
            root = [self.folder("continue", "Continue watching", "jellyfin", role="continue"),
                    self.folder("movies", "Movies", "jellyfin", role="movies"),
                    self.folder("shows", "TV shows", "jellyfin", role="shows")]
            if not self.options.no_youtube:
                root += [self.folder("subscriptions", "Subscriptions", "youtube", role="subscriptions"),
                         self.folder("later", "Watch later", "youtube", role="watch_later")]
            return "OK Player", "list", root
        if node == "continue":
            return "Continue watching", "videos", [self.resumed, self.films[1], self.films[4]]
        if node == "movies":
            if self.options.jellyfin_signed_out:
                raise Refused(503, "unavailable", "Sign in to Jellyfin in OK Player on the computer.")
            return "Movies", "posters", self.films
        if node == "shows":
            return "TV shows", "posters", self.shows()
        if node in ("subscriptions", "later"):
            if self.options.youtube_signed_out:
                raise Refused(503, "unavailable", "Sign in to YouTube in OK Player on the computer.")
            return "YouTube", "videos", self.clips if node == "subscriptions" else self.clips[2:5]
        match = re.fullmatch(r"show:(\d+)(?::(\d+))?", node)
        if match and int(match[1]) < len(SHOWS):
            title, seasons = SHOWS[int(match[1])]
            if match[2] is None:
                return title, "list", [self.folder(f"{node}:{n}", f"Season {n}", "jellyfin", subtitle="7 episodes",
                                                   artwork=self.art(f"{title}{n}")) for n in range(1, seasons + 1)]
            if 1 <= int(match[2]) <= seasons:
                return f"Season {match[2]}", "list", self.queue[self.identify("episode", f"{title}/{match[2]}/1")][0]
        raise Refused(404, "not_found", "This folder is no longer there.")

    def search(self, source, text):
        words = text.casefold()
        if source == "youtube":
            if self.options.youtube_signed_out:
                raise Refused(503, "unavailable", "Sign in to YouTube in OK Player on the computer.")
            found = [c for c in self.clips if words in (c["title"] + " " + c["subtitle"]).casefold()]
            return "YouTube", "videos", found
        if source == "jellyfin":
            return "Movies & TV", "posters", [i for i in self.films + self.shows() if words in i["title"].casefold()]
        raise Refused(400, "source", "This player has no such source.")


# ------------------------------------------------------------------ player

class Player:
    def __init__(self, options):
        self.options, self.library = options, Library(options)
        self.lock = threading.RLock()
        self.id = str(uuid.uuid5(uuid.NAMESPACE_DNS, "fake-player/" + options.name))
        self.keep = Path(options.keep) if options.keep else None
        self.tokens = json.loads(self.keep.read_text()) if self.keep and self.keep.exists() else {}
        self.pairing, self.unconfirmed, self.locked_until, self.lock_time = None, 0, 0, 60
        self.session, self.started, self.seen = secrets.token_urlsafe(16), time.monotonic(), {}
        self.answered = {}
        self.port = options.port
        self.item, self.status, self.base, self.since = None, "idle", 0.0, 0.0
        self.volume, self.muted, self.fullscreen, self.revision, self.message = 80, False, False, 1, None

    # --- playback

    def position(self):
        self.settle()
        moved = time.monotonic() - self.since if self.status == "playing" else 0
        return min(self.base + moved, self.item["duration"]) if self.item else 0.0

    def settle(self):
        now = time.monotonic()
        if self.status == "opening" and now >= self.since:
            if self.item["title"] == "Low Tide":
                self.move("error", self.base)
                self.message = "This film could not be opened."
            else:
                self.move("playing", self.base)
        elif self.status == "playing" and self.base + now - self.since >= self.item["duration"]:
            self.move("ended", self.item["duration"])

    def move(self, status, position):
        self.status, self.base, self.since = status, position, time.monotonic()
        self.revision += 1

    def open(self, item, start):
        self.item, self.message = item, None
        self.move("opening", item.get("progress", 0) * item["duration"] if start == "resume" else 0.0)
        self.since += self.options.opening

    def neighbour(self, step):
        if not self.item or self.item["id"] not in self.library.queue:
            return None
        items, index = self.library.queue[self.item["id"]]
        return items[index + step] if 0 <= index + step < len(items) else None

    def state(self):
        position, item = self.position(), self.item
        return {"revision": self.revision, "status": self.status,
                "item": item and {key: item.get(key) for key in ("title", "subtitle", "artwork")},
                "position": round(position, 3), "duration": item and item["duration"], "volume": self.volume,
                "muted": self.muted, "fullscreen": self.fullscreen,
                "can": {"seek": bool(item) and self.status in ("playing", "paused", "ended"),
                        "next": bool(self.neighbour(1)), "previous": bool(self.neighbour(-1))},
                "message": self.message}

    def once(self, body, run):
        """Runs an action once per id; a repeated id only gets the state."""
        key = body.get("id")
        if not isinstance(key, str) or not key:
            raise Refused(400, "body", "The request has no id.")
        with self.lock:
            if key not in self.answered:
                run()
                self.answered[key] = True
            return self.state()

    def command(self, body):
        action, value = body.get("action"), body.get("value")
        number = isinstance(value, (int, float)) and not isinstance(value, bool)

        def run():
            position = self.position()
            if action == "volume" and number:
                self.volume = max(0, min(100, value))
            elif action == "mute" and isinstance(value, bool):
                self.muted = value
            elif action == "fullscreen" and isinstance(value, bool):
                self.fullscreen = value
            elif action in ("volume", "mute", "fullscreen", "seek", "skip") and not (action in ("seek", "skip") and number):
                raise Refused(400, "value", "This value does not fit the action.")
            elif action not in ("play", "pause", "toggle", "stop", "next", "previous", "seek", "skip"):
                raise Refused(400, "action", "This player does not know that action.")
            elif not self.item:
                raise Refused(409, "idle", "Nothing is playing.")
            elif action == "stop":
                self.item = None
                self.move("idle", 0.0)
            elif action in ("next", "previous"):
                target = self.neighbour(1 if action == "next" else -1)
                if not target:
                    raise Refused(409, "no_item", "There is nothing more in this direction.")
                self.open(target, "resume")
            elif action in ("seek", "skip"):
                target = value if action == "seek" else position + value
                self.move("paused" if self.status == "paused" else "playing", max(0.0, min(target, self.item["duration"])))
            else:
                playing = {"play": True, "pause": False}.get(action, self.status != "playing")
                self.move("playing" if playing else "paused", 0.0 if self.status == "ended" else position)
            self.revision += 1
        return self.once(body, run)

    def play(self, body):
        item = self.library.videos.get(body.get("item"))
        if not item:
            raise Refused(404, "not_found", "This video is no longer there.")
        if body.get("start", "resume") not in ("resume", "beginning"):
            raise Refused(400, "value", "This start is not known.")
        return self.once(body, lambda: self.open(item, body.get("start", "resume")))

    # --- pairing

    def now(self):
        return int(time.monotonic() - self.started)

    def phone(self, header, method, target, body):
        """The client id of the paired phone that signed this, or None."""
        if header is None:
            return None
        if header.lower().startswith("bearer"):
            print("Refused a token that was sent as it is.", flush=True)
            raise Refused(401, "unpaired", "Sign the request instead of sending the token.")
        match = SIGNATURE.fullmatch(header)
        if not match:
            return None
        client, session, at, nonce, mac = match.groups()
        text = "\n".join(["okplayer-1", self.id, session, str(int(at)), nonce, method, target, hashlib.sha256(body).hexdigest()])
        with self.lock:
            key = next((key for key, phone in self.tokens.items() if phone["client"] == client), None)
            if not key:
                return None
            expected = base64.urlsafe_b64encode(hmac.digest(bytes.fromhex(key), text.encode(), "sha256")).rstrip(b"=")
            if not hmac.compare_digest(expected, mac.encode()):
                return None
            now = self.now()
            self.seen = {used: when for used, when in self.seen.items() if when + WINDOW >= now}
            if session != self.session or abs(int(at) - now) > WINDOW or (client, nonce) in self.seen:
                print("Stale signature.", flush=True)
                raise Refused(401, "stale", "This request is out of date. Try again.")
            self.seen[client, nonce] = int(at)
            return client

    def drop_old_pairing(self):
        if self.pairing and time.monotonic() > self.pairing["until"]:
            self.end_unconfirmed()

    def end_unconfirmed(self):
        self.pairing = None
        self.unconfirmed += 1
        if self.unconfirmed >= 3:
            self.unconfirmed, self.locked_until = 0, time.monotonic() + self.lock_time
            self.lock_time = min(self.lock_time * 2, 3600)

    def pair(self, body):
        client, name = body.get("client_id"), body.get("client_name")
        if not isinstance(client, str) or not isinstance(name, str) or body.get("method") != "code":
            raise Refused(400, "body", "The pairing request is not complete.")
        with self.lock:
            self.drop_old_pairing()
            if time.monotonic() < self.locked_until:
                raise Refused(429, "pairing_locked", "Too many codes were not used.", retry_after=math.ceil(self.locked_until - time.monotonic()))
            if self.pairing and self.pairing["client"] != client:
                raise Refused(409, "pairing_busy", "Another phone is pairing now.")
            if self.pairing:
                self.end_unconfirmed()
            code = self.options.code or f"{secrets.randbelow(10 ** 6):06d}"
            self.pairing = {"id": secrets.token_urlsafe(12), "client": client, "name": name[:80], "code": code,
                            "left": 5, "until": time.monotonic() + 60}
            print(f"Pairing code for {name[:80]!r}: {code}", flush=True)
            return {"pairing_id": self.pairing["id"], "expires_in": 60}

    def confirm(self, body):
        with self.lock:
            self.drop_old_pairing()
            if not self.pairing or self.pairing["id"] != body.get("pairing_id"):
                raise Refused(410, "pairing_expired", "This code is no longer valid.")
            if not hmac.compare_digest(str(body.get("code")).encode(), self.pairing["code"].encode()):
                self.pairing["left"] -= 1
                left = self.pairing["left"]
                if left == 0:
                    self.end_unconfirmed()
                raise Refused(403, "wrong_code", "The code is wrong.", attempts_left=left)
            token = secrets.token_urlsafe(32)
            self.tokens = {k: v for k, v in self.tokens.items() if v["client"] != self.pairing["client"]}
            self.tokens[hashlib.sha256(token.encode()).hexdigest()] = {"client": self.pairing["client"], "name": self.pairing["name"]}
            if self.keep:
                self.keep.write_text(json.dumps(self.tokens))
            self.pairing, self.unconfirmed, self.lock_time = None, 0, 60
            print("Paired.", flush=True)
            return {"token": token, "player": self.info(True)}

    def cancel(self, body):
        with self.lock:
            if self.pairing and self.pairing["id"] == body.get("pairing_id"):
                self.end_unconfirmed()
                print("Pairing cancelled.", flush=True)
            return {}

    def unpair(self, phone):
        with self.lock:
            self.tokens = {k: v for k, v in self.tokens.items() if v["client"] != phone}
            if self.keep:
                self.keep.write_text(json.dumps(self.tokens))
            print("Unpaired.", flush=True)
            return {}

    def info(self, paired, host=None):
        info = {"protocol": 1, "id": self.id, "name": self.options.name, "platform": self.options.platform,
                "version": "0.0.0-fake", "auth": ["code"], "fingerprint": None, "paired": paired,
                "session": {"id": self.session, "now": self.now()},
                "capabilities": ["browse", "search", "play", "transport"]}
        if self.options.platform != "tvos":  # An Apple TV leaves these to its own remote.
            info["capabilities"] += ["volume", "fullscreen"]
        if paired:
            kind = "overlay" if host and ipaddress.ip_address(host) in OVERLAY else "lan"
            info["addresses"] = [{"host": host, "port": self.port, "kind": kind}] if host else []
        return info


class Handler(BaseHTTPRequestHandler):
    protocol_version, server_version, sys_version = "HTTP/1.1", "OKPlayerFake", ""
    timeout = 15

    def log_message(self, *args):
        if self.server.player.options.verbose:
            super().log_message(*args)

    def reply(self, status, body, kind="application/json"):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)
        self.close_connection = True

    def handle_one(self, method):
        try:
            status, body = self.answer(method)
        except Refused as refusal:
            status, body = refusal.status, refusal.body
        self.reply(status, body, "image/jpeg" if isinstance(body, bytes) else "application/json")

    def do_GET(self):
        self.handle_one("GET")

    def do_POST(self):
        self.handle_one("POST")

    def check_host(self):
        host = (self.headers.get("Host") or "").rsplit(":", 1)[0].lower()
        if host == "localhost" or host.endswith(".local"):
            return
        try:
            ipaddress.ip_address(host)
        except ValueError:
            raise Refused(403, "host", "This address is not allowed.") from None

    def read_body(self):
        if self.headers.get("Transfer-Encoding"):
            raise Refused(400, "chunked", "Chunked requests are not accepted.")
        length = self.headers.get("Content-Length", "")
        if not length.isdigit():
            raise Refused(411, "length", "The request has no length.")
        if int(length) > REQUEST_LIMIT:
            raise Refused(413, "too_large", "The request is too large.")
        if (self.headers.get("Content-Type") or "").split(";")[0].strip() != "application/json":
            raise Refused(415, "content_type", "Only JSON is accepted.")
        try:
            self.raw = self.rfile.read(int(length))
            body = json.loads(self.raw)
        except ValueError:
            body = None
        if not isinstance(body, dict):
            raise Refused(400, "body", "The request is not a JSON object.")
        return body

    def answer(self, method):
        player = self.server.player
        if self.headers.get("Origin") is not None:
            raise Refused(403, "origin", "Web pages cannot use this.")
        self.check_host()
        url = urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query))
        call = (method, url.path)
        self.raw = b""
        body = self.read_body() if method == "POST" else None
        phone = player.phone(self.headers.get("Authorization"), method, self.path, self.raw)
        if call == ("GET", "/v1/info"):
            return 200, player.info(phone is not None, self.connection.getsockname()[0])
        if call == ("POST", "/v1/pair"):
            return 202, player.pair(body)
        if call == ("POST", "/v1/pair/confirm"):
            return 200, player.confirm(body)
        if call == ("POST", "/v1/pair/cancel"):
            return 200, player.cancel(body)
        if phone is None:
            raise Refused(401, "unpaired", "Pair this phone again.")
        if call == ("GET", "/v1/state"):
            with player.lock:
                return 200, player.state()
        if call == ("POST", "/v1/unpair"):
            return 200, player.unpair(phone)
        if call == ("POST", "/v1/command"):
            return 200, player.command(body)
        if call == ("POST", "/v1/play"):
            return 202, player.play(body)
        if call == ("GET", "/v1/browse"):
            return 200, self.page(player.library.browse(query.get("node")), query.get("cursor"))
        if call == ("GET", "/v1/search"):
            return 200, self.page(player.library.search(query.get("source"), query.get("q", "")), query.get("cursor"))
        if call == ("GET", "/v1/artwork"):
            known = player.library.pictures.get(query.get("id"))
            if not known:
                raise Refused(404, "not_found", "There is no picture.")
            return 200, picture(*known)
        raise Refused(404, "not_found", "This player does not know that request.")

    @staticmethod
    def page(content, cursor):
        title, layout, items = content
        start = int(cursor) if cursor and cursor.isdigit() else 0
        end = start + PAGE
        return {"title": title, "layout": layout, "next": str(end) if end < len(items) else None, "items": items[start:end]}


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def verify_request(self, request, client_address):
        address = ipaddress.ip_address(client_address[0])
        return any(address in network for network in PRIVATE)


def advertise(options, player):
    """Bonjour through macOS's own dns-sd. On loopback the record stays on this Mac."""
    text = ["v=1", f"id={player.id}", f"platform={options.platform}"]
    if options.bind.startswith("127."):
        command = ["dns-sd", "-i", "lo0", "-P", options.name, "_okplayer._tcp", "local", str(player.port),
                   "okplayer-fake.local", options.bind, *text]
    else:
        command = ["dns-sd", "-R", options.name, "_okplayer._tcp", "local", str(player.port), *text]
    return subprocess.Popen(command, stdout=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bind", default="127.0.0.1", help="address to listen on (default: loopback)")
    parser.add_argument("--port", type=int, default=44650, help="0 picks a free port")
    parser.add_argument("--name", default="Desk")
    parser.add_argument("--platform", default="linux", choices=["linux", "macos", "windows", "tvos", "androidtv"])
    parser.add_argument("--advertise", action="store_true", help="advertise with dns-sd (macOS)")
    parser.add_argument("--code", help="always use this pairing code")
    parser.add_argument("--keep", metavar="FILE", help="keep paired phones in FILE between runs")
    parser.add_argument("--opening", type=float, default=0.6, metavar="SECONDS", help="how long a video takes to open")
    parser.add_argument("--no-youtube", action="store_true", help="leave the YouTube folders out")
    parser.add_argument("--youtube-signed-out", action="store_true")
    parser.add_argument("--jellyfin-signed-out", action="store_true")
    parser.add_argument("--https-artwork", metavar="URL", help="use this public picture for every YouTube video")
    parser.add_argument("--verbose", action="store_true", help="print every request")
    options = parser.parse_args()
    player = Player(options)
    server = Server((options.bind, options.port), Handler)
    server.player, player.port = player, server.server_address[1]
    print(f"Fake player {options.name!r} on {options.bind}:{player.port}, id {player.id}", flush=True)
    record = advertise(options, player) if options.advertise else None
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        if record:
            record.terminate()


if __name__ == "__main__":
    main()
