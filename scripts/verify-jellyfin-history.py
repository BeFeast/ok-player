#!/usr/bin/env python3
"""Exercise the isolated Mac preview against the synthetic HTTP fixture only."""

import argparse
from collections import Counter
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
from http.server import ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("hover", ROOT / "scripts/verify-jellyfin-hover.py")
hover = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hover)
USER = "367d08cda7cd4011b0aa63b0c2958c27"
SERVER = "a609c45521834c4792f30218c99c56e5"
PREVIEW = "uk.oklabs.ok-player.unified-preview"
COPY_STEP = 4 * 1024 * 1024
COPY_REVISION = "copy-v1"
SHOW = "de156422da74442e901315986002eb46"
SHOW_TITLE = "Midnight Line"
SEASON = "de156422da74442e901315986002eb47"
EPISODES = {4: "53ad4c677b2043478921541db8745104", 5: "54bd1c677b2043478921541db8745105"}
EDITIONS = {4: "31f12af6db174e4d942a48a45ee70004", 5: "31f12af6db174e4d942a48a45ee70005"}


def comparison_fixture(video, folder):
    # Exercise a second, validator-pinned range even for a small input.
    # An ISO BMFF free box adds no samples and changes no media offsets.
    if video.stat().st_size > COPY_STEP:
        return video
    target = folder / video.name
    shutil.copyfile(video, target)
    padding = COPY_STEP + 16 - target.stat().st_size
    with target.open("ab") as stream:
        stream.write(padding.to_bytes(4, "big") + b"free" + bytes(padding - 8))
    return target


def comparison_ranges(size):
    return [(f"bytes={start}-{min(size, start + COPY_STEP) - 1}", f'"{COPY_REVISION}"' if start else None)
            for start in range(0, size, COPY_STEP)]


class History(hover.Fixture):
    def send_response(self, code, message=None):
        # This server tells no news. The player asks once whether it does, and that is no error.
        if code >= 400 and self.path != "/socket":
            self.server.http_errors[str(int(code))] += 1
        super().send_response(code, message)

    def do_POST(self):
        if self.path == "/Users/AuthenticateByName":
            self.rfile.read(int(self.headers["Content-Length"]))
            self.reply({"ServerId": SERVER, "User": {"Name": "Viewer", "Id": USER}, "AccessToken": "fixture"})
            return
        if self.path == "/Sessions/Playing/Stopped":
            self.server.attempts += 1
            length = int(self.headers["Content-Length"])
            if not 0 < length <= 2048 or 'Token="fixture"' not in self.headers.get("Authorization", ""):
                self.send_error(403)
                return
            report = json.loads(self.rfile.read(length))
            position = report.get("PositionTicks", 0)
            if (report.get("ItemId") != hover.MOVIE or report.get("MediaSourceId") != hover.EDITION
                    or not 80_000_000 < position < self.server.fixture[0]["RunTimeTicks"]
                    or (self.server.copies and (report.get("Failed") is not False or
                        self.server.ranges != self.server.expected or self.server.checks != 2))
                    or set(report) != {"ItemId", "MediaSourceId", "PositionTicks", "Failed"}):
                self.send_error(400)
                return
            self.server.reports.append(position)
            self.server.fixture[0]["UserData"]["PlaybackPositionTicks"] = position
            self.reply(b"", status=204)
            return
        if self.path != "/Sessions/Logout":
            self.server.unexpected_posts += 1
        super().do_POST()

    def do_GET(self):
        path = urlsplit(self.path).path
        if path == f"/Items/{hover.MOVIE}" and 'Token="fixture"' in self.headers.get("Authorization", ""):
            self.reply(self.server.fixture[0])
            return
        if path == f"/Items/{hover.MOVIE}/PlaybackInfo":
            self.server.playback_info += 1
        if path == f"/UserItems/{hover.MOVIE}/UserData":
            self.server.checks += 1
            self.reply(self.server.fixture[0]["UserData"])
        else:
            super().do_GET()

    def reply(self, payload, *args, **kwargs):
        if isinstance(payload, dict) and "MediaSources" in payload:
            payload["MediaSources"][0]["Size"] = self.server.video.stat().st_size
            if self.server.copies:
                payload["MediaSources"][0]["ETag"] = COPY_REVISION
        super().reply(payload, *args, **kwargs)

    def opens_video(self):
        """One opening asks for the start of the file once: one byte, or the decoder's whole first range.

        The player keeps that range, so the decoder does not ask for the start again.
        """
        return self.headers.get("Range", "").startswith("bytes=0-")

    def video_range(self):
        if self.opens_video():
            self.server.stream_probes += 1
        if self.server.copies:
            self.server.ranges.append((self.headers.get("Range"), self.headers.get("If-Range")))
        super().video_range()

    def end_headers(self):
        if self.server.copies and "Range" in self.headers:
            self.send_header("ETag", f'"{COPY_REVISION}"')
        super().end_headers()


class Series(History):
    """Two distinct Direct Play items, backed by one disposable synthetic video."""

    def episode(self, number):
        progress = {"ItemId": EPISODES[number], "Played": False, "PlayCount": 0, "PlaybackPositionTicks": 0}
        if number == 4:
            progress.update(LastPlayedDate="2026-01-01T00:00:00Z", PlayCount=1, PlaybackPositionTicks=80_000_000)
        return {
            "Id": EPISODES[number], "ParentId": SEASON, "SeriesId": SHOW, "SeriesName": SHOW_TITLE,
            "Name": "Last Train" if number == 4 else "The Tunnel", "Type": "Episode",
            "IndexNumber": number, "ParentIndexNumber": 1, "UserData": progress,
            "RunTimeTicks": self.server.fixture[0]["RunTimeTicks"], "MediaSourceCount": 1, "MediaType": "Video",
        }

    def episodes(self, numbers):
        rows = [self.episode(n) for n in numbers]
        self.reply({"Items": rows, "TotalRecordCount": len(rows)})

    def do_GET(self):
        uri = urlsplit(self.path)
        path, params = uri.path, parse_qs(uri.query)
        if 'Token="fixture"' not in self.headers.get("Authorization", ""):
            self.send_error(401)
            return
        if hover.asks_for_folders(uri):
            self.reply_folders(uri, hover.folder_row(hover.STORAGE, "series", hover.DISKS),
                               hover.folder_row(SHOW, SHOW_TITLE, hover.STORAGE, "Series"),
                               hover.folder_row(SEASON, "Season 1", SHOW, "Season"))
        elif path == "/UserViews":
            self.reply({"Items": [{"Name": "Series", "Id": hover.FOLDER, "Type": "CollectionFolder",
                                   "CollectionType": "tvshows"}]})
        elif path == "/UserItems/Resume":
            self.episodes([4])
        elif path == "/Items":
            if "ids" in params:
                ids = params["ids"][0].split(",")
                self.episodes(n for n, item in EPISODES.items() if item in ids)
            elif "searchTerm" in params:
                if params["searchTerm"] == [SHOW_TITLE]:
                    self.server.events.append("series-search")
                    self.episodes([4, 5])
                else:
                    self.episodes([])
            else:
                self.episodes([4, 5])
        elif path == "/Shows/NextUp":
            self.episodes([5])
        elif path == f"/Shows/{SHOW}/Episodes":
            anchor = next((n for n, item in EPISODES.items() if params.get("startItemId") == [item]), None)
            if anchor is None or params.get("limit") != ["2"] or params.get("isMissing") != ["false"]:
                self.send_error(400)
                return
            self.server.events.append(f"following-{anchor}")
            self.episodes([4, 5] if anchor == 4 else [5])
        else:
            for n, item in EPISODES.items():
                if path == f"/Items/{item}":
                    self.reply(self.episode(n))
                    return
                if path == f"/Items/{item}/Ancestors":
                    # A search shows an episode only when every folder above it may be shown.
                    self.reply([{"Name": "Season 1", "Id": SEASON, "Type": "Season", "ParentId": SHOW},
                                {"Name": SHOW_TITLE, "Id": SHOW, "Type": "Series", "ParentId": hover.FOLDER},
                                {"Name": "Series", "Id": hover.FOLDER, "Type": "CollectionFolder",
                                 "CollectionType": "tvshows"}])
                    return
                if path == f"/Items/{item}/PlaybackInfo":
                    self.reply({"MediaSources": [{"Id": EDITIONS[n], "Protocol": "File",
                                "SupportsDirectPlay": True, "Container": "mp4",
                                "RunTimeTicks": self.server.fixture[0]["RunTimeTicks"]}]})
                    return
                if path == f"/Videos/{item}/stream" and params.get("mediaSourceId") == [EDITIONS[n]]:
                    if self.opens_video():
                        self.server.events.append(f"play-{n}")
                    self.video_range()
                    return
                if path == f"/UserItems/{item}/UserData":
                    self.server.checks += 1
                    self.reply(self.episode(n)["UserData"])
                    return
            self.send_error(404)


def library_node(n, name, kind, parent=None, **fields):
    row = {"Id": f"{n:032x}", "Name": name, "Type": kind,
           "IsFolder": kind in {"CollectionFolder", "Folder", "MusicAlbum"}, **fields}
    if parent is not None:
        row["ParentId"] = f"{parent:032x}"
    return row


class Libraries(History):
    """No server media, artwork or progress. The running movie is local."""

    accounts = {"Viewer": (USER, "viewer-fixture"), "Guest": ("ef872ea1f5614aa7aa9271f1d97a0807", "guest-fixture")}
    # A mixed collection keeps the original folder and manual paging checks.
    # Two distinct Music roots exercise album projection without flattening them.
    vinyl = library_node(1, "Vinyl", "CollectionFolder", CollectionType="mixed")
    live = library_node(2, "Live Sessions", "CollectionFolder", CollectionType="music")
    records = library_node(9, "Studio Releases", "CollectionFolder", CollectionType="music")
    cinema = library_node(3, "Cinema", "CollectionFolder", CollectionType="movies")
    hidden = library_node(4, "Adult", "CollectionFolder", CollectionType="movies")
    # A CollectionFolder lists the children of a physical storage folder.
    # Only the translated user-facing parent appears in the ancestry chain.
    studio = library_node(5, "Studio", "Folder", 40)
    # The list of all folders has the storage folders too. Their parent is not in it, so a name like
    # "Adult" hides nothing there.
    storage = [library_node(40, "Vinyl", "Folder", 90), library_node(41, "Adult", "Folder", 90)]
    album = library_node(6, "Night Shift", "MusicAlbum", 5, Artists=["Midnight Quartet"])
    stage = library_node(7, "On Stage", "MusicAlbum", 2, AlbumArtists=[{"Name": "The Signals"}],
                         ProductionYear=1992, RunTimeTicks=2_900_000_000)
    pages = {
        vinyl["Id"]: ("Vinyl", [studio]),
        live["Id"]: ("Live Sessions", [stage]),
        stage["Id"]: ("On Stage", [
            library_node(10, "Overture", "Audio", 7, IndexNumber=1, ParentIndexNumber=1,
                         Artists=["The Signals"], RunTimeTicks=1_200_000_000),
            library_node(11, "Encore", "Audio", 7, IndexNumber=2, ParentIndexNumber=1,
                         Artists=["The Signals"], RunTimeTicks=1_700_000_000),
        ]),
        cinema["Id"]: ("Cinema", [library_node(8, "Midnight", "Movie", 3, MediaType="Video",
                                                MediaSourceCount=1, RunTimeTicks=300_000_000)]),
        studio["Id"]: ("Studio", [album]),
        album["Id"]: ("Night Shift", [
            library_node(100 + n, f"Track {n:02d}", "Audio", 6, MediaType="Audio", Album="Night Shift",
                         Artists=["Midnight Quartet"], IndexNumber=n, RunTimeTicks=1_235_000_000)
            for n in range(1, 38)
        ]),
    }

    def record(self, action):
        # Only fixture constants enter evidence. Never retain headers or raw requests.
        self.server.events.append(f"{self.server.account}/{action}")

    def authorized(self):
        account = self.server.account
        if account is None:
            return False
        tokens = [v for v in self.headers.get("Authorization", "").split(", ") if v.startswith("Token=")]
        return tokens == [f'Token="{self.accounts[account][1]}"']

    def do_POST(self):
        raw = self.headers.get("Content-Length", "0")
        if not raw.isdecimal() or len(raw) > 4 or int(raw) > 2048:
            self.send_error(400)
            return
        length = int(raw)
        if self.path == "/Users/AuthenticateByName" and self.server.account is None:
            if not length or "Token=" in self.headers.get("Authorization", ""):
                self.send_error(403)
                return
            try:
                credentials = json.loads(self.rfile.read(length))
            except ValueError:
                self.send_error(400)
                return
            for name, (user_id, token) in self.accounts.items():
                if credentials == {"Username": name, "Pw": "fixture"}:
                    self.server.account = name
                    self.record("login")
                    self.reply({"User": {"Id": user_id, "Name": name}, "ServerId": SERVER, "AccessToken": token})
                    return
        elif self.path == "/Sessions/Logout" and self.authorized() and not length:
            self.record("logout")
            self.server.account = None
            self.reply(b"", status=204)
            return
        self.server.unexpected_posts += 1
        if self.path.startswith("/Sessions/Playing"):
            self.server.attempts += 1
        self.send_error(403)

    def do_GET(self):
        uri = urlsplit(self.path)
        params = parse_qs(uri.query, keep_blank_values=True)
        if not self.authorized() or any(len(v) != 1 for v in params.values()):
            self.send_error(401)
            return
        if self.path == "/socket":
            self.send_error(404)
            return
        args = {key: values[0] for key, values in params.items()}
        if any(key.lower() in {"api_key", "token", "x-emby-token", "userid"} for key in args):
            self.send_error(403)
            return
        viewer = self.server.account == "Viewer"
        if uri.path == "/Users/Me" and not args:
            self.reply({"Id": self.accounts[self.server.account][0], "Name": self.server.account})
            return
        if uri.path == "/UserViews" and args == {"includeExternalContent": "false"}:
            renamed = viewer and "Viewer/Live Sessions" in self.server.events
            roots = [self.cinema]
            if viewer:
                second = dict(self.live, Name="Concerts") if renamed else self.live
                roots = [self.vinyl, second, self.records, self.cinema, self.hidden]
            self.record("renamed" if renamed else "views")
            self.reply({"Items": roots, "TotalRecordCount": len(roots)})
            return
        if hover.asks_for_folders(uri):
            rows = [*self.storage, self.studio] if viewer else []
            self.record("folders")
            self.reply_folders(uri, *rows)
            return
        movie = self.pages[self.cinema["Id"]][1][0]
        if viewer and uri.path == f"/Items/{movie['Id']}" and not args:
            self.reply(movie)
            return
        if viewer and uri.path == f"/Items/{movie['Id']}/PlaybackInfo" and not args:
            self.record("edition")
            self.reply({"MediaSources": [{"Id": hover.EDITION, "Protocol": "File", "SupportsDirectPlay": True,
                                          "Container": "mp4", "Name": "Original", "RunTimeTicks": movie["RunTimeTicks"],
                                          "MediaStreams": [{"Type": "Video", "Codec": "h264", "Height": 720}]}]})
            return
        if (viewer and uri.path == "/Items" and args.get("ids") == movie["Id"]
                and "People" in args.get("fields", "") and args.get("enableUserData") == "false"):
            self.record("details")
            self.reply({"Items": [movie], "TotalRecordCount": 1})
            return
        # The film page asks for its shelf of similar films once. The only film
        # here has none, so the page must stay without that shelf.
        if (viewer and uri.path == f"/Items/{movie['Id']}/Similar" and args.get("limit") == "16"
                and args.get("enableUserData") == "true" and args.keys() <= {"limit", "enableUserData", "fields"}):
            self.record("similar")
            self.reply({"Items": [], "TotalRecordCount": 0})
            return
        if viewer and uri.path == f"/Items/{self.studio['Id']}/Ancestors" and not args:
            self.record("studio-ancestry")
            self.reply([self.vinyl])
            return
        if uri.path == "/Items" and "parentId" in args:
            parent = args["parentId"]
            if parent not in self.pages or (not viewer and parent != self.cinema["Id"]):
                self.record("forbidden-parent")
                self.send_error(401)
                return
            name, rows = self.pages[parent]
            start = args.get("startIndex")
            private = viewer and parent == self.vinyl["Id"] and "Viewer/renamed" in self.server.events
            # Music bypasses storage folders and asks only for albums under
            # this library or the ordered audio of the chosen album.
            music = parent in (self.live["Id"], self.stage["Id"])
            if music:
                albums = parent == self.live["Id"]
                expected = {"includeItemTypes": "MusicAlbum" if albums else "Audio",
                            "sortBy": ("AlbumArtist,ProductionYear,SortName" if albums
                                       else "ParentIndexNumber,IndexNumber,SortName"),
                            "sortOrder": "Ascending,Ascending,Ascending" if albums else "Ascending"}
                if any(args.pop(key, None) != value for key, value in expected.items()):
                    self.record("invalid-music-query")
                    self.send_error(400)
                    return
            elif parent != self.album["Id"]:
                # Sortable directories request an explicit server order before
                # pagination; intrinsically ordered items (like albums) omit it.
                if args.pop("sortBy", None) != "SortName" or args.pop("sortOrder", None) != "Ascending":
                    self.record("invalid-page")
                    self.send_error(400)
                    return
            if (args.get("recursive") != ("true" if music else "false") or args.get("limit") != "36"
                    or args.get("collapseBoxSetItems") != "false"
                    or args.get("enableUserData") != ("false" if private or music else "true")
                    or args.get("enableTotalRecordCount") != "true"
                    or start not in ("0", "36") or int(start) >= len(rows)
                    or args.keys() - {"parentId", "recursive", "limit", "startIndex", "fields", "collapseBoxSetItems",
                                      "enableUserData", "enableTotalRecordCount"}):
                self.record("invalid-page")
                self.send_error(400)
                return
            offset = int(start)
            if parent == self.album["Id"]:
                name += f"@{offset}"
            self.record("private-" + name if private else name)
            self.reply({"Items": rows[offset:offset + 36], "TotalRecordCount": len(rows), "StartIndex": offset})
            return
        # The existing video shelves may refresh alongside the browser. They
        # are empty, so there is no reason to probe ancestors or download media.
        if uri.path == "/UserItems/Resume" and args.get("mediaTypes") == "Video" and args.get("limit") == "36":
            self.record("resume")
        elif (uri.path == "/Items" and args.get("sortBy") in {"DatePlayed", "DateCreated"}
              and args.get("limit") in {"36", "72"} and args.get("startIndex", "0") == "0"
              and "ids" not in args and "searchTerm" not in args):
            self.record(args["sortBy"])
        else:
            if uri.path.endswith("/UserData"):
                self.server.checks += 1
            self.record("unexpected-get")
            self.send_error(404)
            return
        self.reply({"Items": [], "TotalRecordCount": 0})

    @staticmethod
    def ordered(events):
        # Revalidating UserViews and reopening the private root are allowed.
        # Back navigation must not reread every page or silently scan siblings.
        # Each policy reads its libraries and then, on its own time, the list of all folders once.
        for account in ("Viewer", "Guest"):
            policies = events.count(f"{account}/views") + events.count(f"{account}/renamed")
            if not 1 <= events.count(f"{account}/folders") <= policies:
                return False
        navigation = []
        for event in events:
            action = event.split("/", 1)[1]
            if action in ("resume", "DatePlayed", "DateCreated", "folders"):
                continue
            if action in ("views", "renamed", "private-Vinyl") and event in navigation:
                continue
            navigation.append(event)
        return navigation == [
            "Viewer/login", "Viewer/views", "Viewer/Vinyl", "Viewer/studio-ancestry", "Viewer/Studio",
            "Viewer/Night Shift@0", "Viewer/Night Shift@36", "Viewer/Live Sessions", "Viewer/On Stage",
            "Viewer/Cinema", "Viewer/edition", "Viewer/details", "Viewer/similar",
            # The movie that plays on into Private Session is opened from its folder once more.
            "Viewer/renamed", "Viewer/Cinema", "Viewer/private-Vinyl", "Viewer/studio-ancestry", "Viewer/logout",
            "Guest/login", "Guest/views", "Guest/Cinema", "Guest/logout",
        ]


def preview_executable(bundle):
    app = bundle.resolve(strict=True)
    if app.suffix != ".app" or "Applications" in app.parts:
        raise SystemExit("Use a separate, uninstalled preview bundle")
    with (app / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    executable = (app / "Contents/MacOS" / info["CFBundleExecutable"]).resolve(strict=True)
    if info["CFBundleIdentifier"] != PREVIEW or executable.parent != app / "Contents/MacOS":
        raise SystemExit("Unexpected preview identity or executable")
    subprocess.run(["codesign", "--verify", "--strict", str(app)], check=True)
    return executable


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--appearance", choices=["light", "dark"], required=True)
    parser.add_argument("--mode", choices=["history", "copies", "series", "libraries"], default="history")
    args = parser.parse_args()
    binary = preview_executable(args.app)
    video = args.fixture.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise SystemExit("Use a fresh evidence directory")
    with tempfile.TemporaryDirectory(prefix="okp-jellyfin-") as folder:
        profile = Path(folder).resolve() / "profile"
        profile.mkdir(mode=0o700)
        if any(profile.iterdir()) or profile.is_symlink() or not profile.is_absolute() or profile.stat().st_mode & 0o077:
            raise SystemExit("Verification profile must be new and isolated")
        scenario = "jellyfin-history.json" if args.mode == "history" else f"unified-{args.mode}.json"

        def launch(movie, port):
            env = {k: v for k, v in os.environ.items() if not k.startswith("OKP_")}
            env["OKP_VERIFY_JELLYFIN_PORT"] = str(port)
            return subprocess.run([
                str(binary), f"--verify-scenario={ROOT / 'macos/verification' / scenario}",
                f"--verify-fixture={movie}", f"--verify-output={output}", f"--verify-profile={profile}",
                f"--verify-appearance={args.appearance}",
            ], env=env, timeout=130, check=False).returncode

        return run_fixture(args.mode, video, output, args.appearance, profile, launch)


def run_fixture(mode, video, output, appearance, profile, launch, *, ffmpeg=None):
    """Exercise the same synthetic server and assertions with either preflighted launcher."""
    series = mode == "series"
    libraries = mode == "libraries"
    handler = {"series": Series, "libraries": Libraries}.get(mode, History)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        server.copies = mode == "copies"
        server.events = []
        server.account = None
        if libraries:
            if video.name != "Midnight.mp4" or not video.is_file():
                raise ValueError("Pass the synthetic Midnight.mp4 fixture")
            # Isolate local playback from neighboring files, subtitles and artwork.
            video = Path(shutil.copyfile(video, profile.parent / video.name))
        else:
            server.fixture = hover.make_fixture(video, ffmpeg)
            # Deliberately ignore enableUserData=false. The client must redact even
            # when a server includes UserData during a private session.
            server.fixture[0]["UserData"] = {
                "ItemId": hover.MOVIE, "LastPlayedDate": "2026-01-01T00:00:00.1234567Z",
                "Played": False, "PlaybackPositionTicks": 80_000_000, "PlayCount": 1,
            }
        if server.copies:
            video = comparison_fixture(video, profile.parent)
            server.ranges = []
            server.expected = comparison_ranges(video.stat().st_size) * 2
        server.video = video
        server.sheets = 0
        server.subtitle_requests = []
        server.attempts = server.unexpected_posts = server.checks = 0
        server.playback_info = server.stream_probes = 0
        server.http_errors = Counter()
        server.reports = []
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            code = launch(video, server.server_port)
        except subprocess.TimeoutExpired:
            # Retain the fixture counters even if the app never writes a report.
            code = 124
        finally:
            server.shutdown()
            thread.join()
        evidence = {"appearance": appearance, "isolated_profile": True,
                    "writes": server.attempts, "position_ticks": server.reports,
                    "unexpected_posts": server.unexpected_posts, "user_data_checks": server.checks}
        if ffmpeg is None:
            evidence["preview"] = PREVIEW
        if libraries:
            evidence.update(library_events=server.events, ordered=Libraries.ordered(server.events),
                            http_errors=server.http_errors)
        elif series:
            evidence.update(episode_events=server.events)
        elif server.copies:
            evidence.update(bytes_per_copy=video.stat().st_size, ranges=len(server.ranges),
                            expected_ranges=len(server.expected), two_pinned_reads=server.ranges == server.expected)
        else:
            evidence.update(playback_info_requests=server.playback_info, stream_probes=server.stream_probes,
                            http_errors=server.http_errors)
        (output / "fixture-result.json").write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence), flush=True)
        if code:
            return code
        result = json.loads((output / "app-result.json").read_text())
        if libraries:
            return int(result.get("status") != "passed" or not evidence["ordered"] or bool(server.http_errors)
                       or server.attempts != 0 or server.unexpected_posts != 0 or server.account is not None)
        if series:
            expected = ["play-4", "following-4", "series-search", "play-4", "following-4", "play-5", "following-5"]
            return int(result.get("status") != "passed" or server.events != expected
                       or server.attempts != 0 or server.unexpected_posts != 0 or server.checks != 0)
        return int(result.get("status") != "passed" or server.attempts != 1 or len(server.reports) != 1
                   or server.unexpected_posts or server.checks != 2
                   or (server.copies and server.ranges != server.expected))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ValueError as error:
        raise SystemExit(str(error)) from error
