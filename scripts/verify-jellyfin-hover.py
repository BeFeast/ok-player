#!/usr/bin/env python3
"""Serve only the synthetic Midnight fixture to macOS local-media-tools.

Run as python3 scripts/verify-jellyfin-hover.py path/to/Midnight.mp4 -- app [args...]
or omit the command to print a loopback port and serve until interrupted.
"""

import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import parse_qs, urlsplit


MOVIE = "c30fc5b63d8e4a96a5a930e70298a452"
EDITION = "911e248912bd4b6698692c0fc76d6bb8"
SUBTITLES = {
    0: ("heb", "הרכבת האחרונה מגיעה."),
    1: ("rus", "Ночной экспресс прибывает."),
}
FOLDER = "960c62bad83a41628da1ef5089b3a944"
ACTORS = [
    ("714674a5eed849b4b10523c35ec2afa7", "Lea Hart", "Mira"),
    ("2a308ae62f4b4531b83617e41921fd61", "Ellis Lane", "The conductor"),
    ("a3a48ae47c2b4a5c88f6e607f8b3732e", "Nina Ray", "Noa"),
]


def make_fixture(path, ffmpeg=None):
    if path.name != "Midnight.mp4" or not path.is_file():
        raise ValueError("Pass the synthetic Midnight.mp4 fixture")
    if ffmpeg is None:
        duration = float(subprocess.check_output([
            "ffprobe", "-v", "error", "-show_entries", "format=duration",
            "-of", "default=nw=1:nk=1", str(path),
        ]))
        ffmpeg = "ffmpeg"
    else:
        # Hosted verification ships one pinned encoder and no companion ffprobe.
        probe = subprocess.run([ffmpeg, "-nostdin", "-hide_banner", "-i", path,
                                "-t", "0", "-c", "copy", "-f", "null", "-"],
                               capture_output=True, timeout=20, check=True)
        stamp = re.search(rb"Duration: (\d+):(\d+):([\d.]+)", probe.stderr)
        if not stamp:
            raise ValueError("Missing synthetic movie duration")
        duration = int(stamp[1]) * 3600 + int(stamp[2]) * 60 + float(stamp[3])
    if not 25 <= duration <= 600:
        raise ValueError("Expected a short synthetic video")
    interval = max(1000, math.ceil(duration * 1000 / 64))
    grid = {
        "Width": 160, "Height": 90, "TileWidth": 8, "TileHeight": 8,
        "Interval": interval, "ThumbnailCount": math.ceil(duration * 1000 / interval),
    }
    # Prepare the sheet before the app starts so measurements exclude encoding.
    sheet = subprocess.check_output([
        ffmpeg, "-nostdin", "-v", "error", "-i", str(path), "-an",
        "-vf", f"fps=1000/{interval}:start_time=0:round=up,"
        "scale=160:90:force_original_aspect_ratio=decrease,pad=160:90:-1:-1,tile=8x8",
        "-frames:v", "1", "-c:v", "mjpeg", "-q:v", "2", "-f", "image2pipe", "-",
    ], timeout=45)
    if not sheet.startswith(b"\xff\xd8"):
        raise ValueError("Could not generate Trickplay JPEG")
    # A single synthetic avatar, exercising both image and initials paths.
    portrait = subprocess.check_output([
        ffmpeg, "-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "color=c=0x234661:s=96x96,drawbox=x=24:y=20:w=48:h=54:c=0x15192E:t=fill,"
        "drawbox=x=30:y=65:w=36:h=31:c=0xFFA245:t=fill,drawbox=x=34:y=33:w=28:h=29:c=0xE8BC96:t=fill",
        "-frames:v", "1", "-c:v", "mjpeg", "-f", "image2pipe", "-",
    ], timeout=45)
    movie = {
        "Id": MOVIE, "Name": "Midnight", "Type": "Movie", "MediaType": "Video",
        "RunTimeTicks": round(duration * 10_000_000), "MediaSourceCount": 1,
    }
    return movie, grid, sheet, portrait


def chaptered_copy(source, folder, duration, ffmpeg="ffmpeg"):
    # Exercise the same libmpv chapter list the player gets from a real file.
    target = Path(folder) / "Midnight.mp4"
    marks = [(0, "Last train"), (6250, "The platform"), (16000, "The signal"), (24000, "Home")]
    ends = [start for start, _ in marks[1:]] + [round(duration * 1000)]
    metadata = ";FFMETADATA1\n" + "".join(
        f"[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}\ntitle={name}\n"
        for (start, name), end in zip(marks, ends)
    )
    subprocess.run([
        ffmpeg, "-v", "error", "-i", str(source), "-f", "ffmetadata", "-i", "pipe:0",
        "-map", "0:v", "-map", "0:a?", "-map_chapters", "1", "-c", "copy", "-movflags", "+faststart",
        str(target),
    ], input=metadata.encode(), check=True, timeout=45)
    return target


# The player asks once for every folder of the server, to learn which ones are hidden.
FOLDER_LIST = {
    "recursive": "true", "includeItemTypes": "Folder,Series,Season,PhotoAlbum,MusicArtist",
    "fields": "Tags,Genres,CustomRating,ParentId", "collapseBoxSetItems": "false", "enableImages": "false",
    "enableUserData": "false", "sortBy": "SortName", "startIndex": "0", "limit": "500",
}


def folder_row(key, name, parent, kind="Folder"):
    return {"Id": key, "Name": name, "Type": kind, "ParentId": parent, "IsFolder": True}


# A library has its storage directory in that list. What is above it is not listed.
DISKS = "d0000000000000000000000000000000"
STORAGE = "d0000000000000000000000000000001"


def asks_for_folders(uri):
    return uri.path == "/Items" and parse_qs(uri.query).get("includeItemTypes") == [FOLDER_LIST["includeItemTypes"]]


class Fixture(BaseHTTPRequestHandler):
    def reply_folders(self, uri, *rows):
        """All folders on one page, for exactly this question."""
        if parse_qs(uri.query, keep_blank_values=True) == {key: [value] for key, value in FOLDER_LIST.items()}:
            self.reply({"Items": list(rows), "TotalRecordCount": len(rows)})
        else:
            self.send_error(400)

    def log_message(self, *_):
        pass

    def reply(self, payload, kind="application/json", status=200, content_range=None):
        data = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
        self.send_response(status)
        # This HTTP/1.0 handler serves one request per socket. Without an
        # explicit close, a pooled client can send the next Range probe after
        # reading Content-Length bytes but before the socket is shut down.
        self.send_header("Connection", "close")
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        if content_range:
            self.send_header("Content-Range", content_range)
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 <= length <= 4096:
            self.send_error(413)
            return
        self.rfile.read(length)
        if self.path == "/QuickConnect/Initiate":
            self.reply({"Code": "012345", "Secret": "fixture"})
        elif self.path == "/Users/AuthenticateByName":
            self.reply({"User": {"Name": "Viewer"}, "AccessToken": "fixture"})
        elif self.path == "/Sessions/Logout":
            self.reply({})
        else:
            self.send_error(404)

    def do_GET(self):
        uri = urlsplit(self.path)
        params = parse_qs(uri.query)
        movie, grid, sheet, portrait = self.server.fixture
        if asks_for_folders(uri):
            self.reply_folders(uri, folder_row(STORAGE, "movies", DISKS))
        elif uri.path == "/QuickConnect/Connect":
            self.reply({"Authenticated": False})
        elif uri.path == "/UserViews":
            self.reply({"Items": [{
                "Name": "Movies", "Id": FOLDER, "Type": "CollectionFolder",
                "CollectionType": "movies",
            }]})
        elif uri.path == f"/Items/{MOVIE}/Ancestors":
            self.reply([{
                "Name": "Movies", "Id": FOLDER, "Type": "CollectionFolder",
                "CollectionType": "movies",
            }])
        elif uri.path == "/UserItems/Resume":
            self.reply({"Items": [], "TotalRecordCount": 0})
        elif uri.path == "/Items":
            row = dict(movie)
            if params.get("includeItemTypes") == ["Movie"] and "startIndex" in params and "parentId" not in params:
                rows = [
                    dict(row, Id="0f7f511162bd420abe5bf5d3d76b28fb", Name="Dawn", ProductionYear=2023,
                         Genres=["Drama"], UserData={"Played": True}),
                    dict(row, ProductionYear=2025, Genres=["Mystery", "Drama"]),
                    dict(row, Id="1f7f511162bd420abe5bf5d3d76b28fb", Name="Tomorrow", ProductionYear=2026,
                         Genres=["Comedy"], UserData={"IsFavorite": True})
                ]
                self.reply({"Items": rows, "TotalRecordCount": len(rows)})
                return
            if params.get("personIds") == [ACTORS[0][0]]:
                other = dict(row, Id="8f7f511162bd420abe5bf5d3d76b28fb", Name="Night Local", ProductionYear=2024)
                self.reply({"Items": [row, other], "TotalRecordCount": 2})
                return
            if "People" in params.get("fields", [""])[0] and params.get("ids") == [MOVIE]:
                row["People"] = [{"Id": key, "Name": name, "Role": role, "Type": "Actor"}
                                 for key, name, role in ACTORS]
                row["People"].append({"Name":"Morgan Park","Type":"Director"})
                row.update(CommunityRating=7.8, CriticRating=86, OfficialRating="PG")
                row["Chapters"] = [{"Name": "Last train", "StartPositionTicks": 0},
                                   {"Name": "The signal", "StartPositionTicks": 160_000_000}]
            if params.get("fields") == ["Trickplay"] and params.get("ids") == [MOVIE]:
                row["Trickplay"] = {EDITION: {"160": grid}}
            self.reply({"Items": [row], "TotalRecordCount": 1})
        elif uri.path == f"/Items/{ACTORS[0][0]}/Images/Primary":
            self.reply(portrait, "image/jpeg")
        elif uri.path == f"/Items/{MOVIE}/PlaybackInfo":
            self.reply({"MediaSources": [{
                "Id": EDITION, "Protocol": "File", "SupportsDirectPlay": True,
                "Container": "mp4", "RunTimeTicks": movie["RunTimeTicks"],
                "Name": "Original", "Bitrate": 4200000,
                "MediaStreams": [
                    {"Type": "Video", "Codec": "h264", "Height": 720},
                    {"Type": "Audio", "Codec": "aac", "Index": 2, "Language": "eng", "Channels": 2},
                ] + [
                    {"Type": "Subtitle", "Codec": "subrip", "Index": index, "Language": language,
                     "IsExternal": True, "IsTextSubtitleStream": True, "DeliveryMethod": None}
                    for index, (language, _) in SUBTITLES.items()
                ],
            }]})
        elif match := re.fullmatch(rf"/Videos/{MOVIE}/{EDITION}/Subtitles/([01])/0/Stream\.srt", uri.path):
            if uri.query or 'Token="fixture"' not in self.headers.get("Authorization", ""):
                self.send_error(401)
                return
            index = int(match.group(1))
            self.server.subtitle_requests.append(index)
            text = f"1\n00:00:06,000 --> 00:00:09,000\n{SUBTITLES[index][1]}\n"
            self.reply(text.encode(), "application/x-subrip")
        elif uri.path in (f"/Videos/{MOVIE}/stream", f"/Items/{MOVIE}/Download"):
            self.video_range()
        elif (uri.path == f"/Videos/{MOVIE}/Trickplay/160/0.jpg"
              and params.get("mediaSourceId") == [EDITION]):
            self.server.sheets += 1
            self.reply(sheet, "image/jpeg")
        else:
            self.send_error(404)

    def video_range(self):
        size = self.server.video.stat().st_size
        match = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
        if match:
            start, end = map(int, match.groups())
            if 0 <= start <= end < size and end - start < 16 * 1024 * 1024:
                with self.server.video.open("rb") as video:
                    video.seek(start)
                    chunk = video.read(end - start + 1)
                self.reply(chunk, "video/mp4", 206, f"bytes {start}-{end}/{size}")
                return
        self.send_error(416)


def main(args):
    if len(args) != 1 and (len(args) < 3 or args[1] != "--"):
        raise SystemExit(__doc__)
    video = Path(args[0]).absolute()

    def launch(port):
        env = dict(os.environ, OKP_VERIFY_JELLYFIN_PORT=str(port))
        return subprocess.run(args[2:], env=env, check=False).returncode

    return run_fixture(video, launch if len(args) > 1 else None)


def run_fixture(video, launch, *, ffmpeg=None, output=None):
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.fixture = make_fixture(video, ffmpeg)
        server.video = chaptered_copy(video, folder, server.fixture[0]["RunTimeTicks"] / 10_000_000,
                                      ffmpeg or "ffmpeg")
        server.sheets = 0
        server.subtitle_requests = []
        port = str(server.server_port)
        print(f"OKP_VERIFY_JELLYFIN_PORT={port}", flush=True)
        if launch is None:
            server.serve_forever()
            return 0
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            code = launch(server.server_port)
        except subprocess.TimeoutExpired as error:
            # TimeoutExpired includes the entire command line and private paths.
            raise ValueError(f"Jellyfin tools app timed out after {error.timeout}s") from None
        finally:
            server.shutdown()
            thread.join()
            print(f"Trickplay JPEG requests: {server.sheets}", flush=True)
            print(f"External subtitle requests: {server.subtitle_requests}", flush=True)
            if output is not None:
                (output / "fixture-result.json").write_text(json.dumps({
                    "trickplay_requests": server.sheets, "subtitle_requests": server.subtitle_requests,
                }) + "\n")
        return code or int(server.sheets != 1 or sorted(server.subtitle_requests) != [0, 1])


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except ValueError as error:
        raise SystemExit(str(error)) from error
