"""Exercise the native feedback video bridge using a private loopback outbox."""
import ctypes as c
from email.parser import BytesParser
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import sys
import tempfile
import threading


def verify(library, directory):
    lib = c.CDLL(str(Path(library).resolve()))
    lib.okp_feedback_free.argtypes = [c.c_void_p]
    lib.okp_feedback_free.restype = None
    source = directory / "personal-recording.mp4"
    data = b"\0\0\0\x14ftypisom\0\0\0\x01mp42" + bytes(range(256)) * 4096
    source.write_bytes(data)
    posts = []

    def call(name, *args):
        fn = getattr(lib, "okp_feedback_" + name)
        inputs = [] if name == "select_video" else [bytes(directory), server.server_port]
        types = [] if not inputs else [c.c_char_p, c.c_uint16]
        fn.argtypes = types + [c.c_char_p] * len(args)
        fn.restype = c.c_void_p
        pointer = fn(*inputs, *args)
        assert pointer
        try:
            raw = c.string_at(pointer)
            assert bytes(source) not in raw and b"video_id" not in raw
            return json.loads(raw)
        finally:
            lib.okp_feedback_free(pointer)

    class Service(BaseHTTPRequestHandler):
        def do_POST(self):
            assert self.path == "/api/feedback/ok-player"
            data = self.rfile.read(int(self.headers["Content-Length"]))
            assert source.name.encode() not in data and b"digest" not in data
            headers = b"Content-Type: " + self.headers["Content-Type"].encode()
            parts = BytesParser().parsebytes(headers + b"\r\n\r\n" + data).get_payload()
            fields = {p.get_param("name", header="content-disposition"): p for p in parts}
            assert len(fields) == len(parts)
            posts.append(fields)
            if len(posts) == 1:
                self.close_connection = True
                return
            self.send_response(503)
            self.end_headers()

        def log_message(self, *_):
            pass

    with HTTPServer(("127.0.0.1", 0), Service) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            for suffix, header in (
                ("mov", b"\0\0\0\x14ftypqt  "),
                ("webm", b"\x1a\x45\xdf\xa3" + bytes(8)),
            ):
                other = directory / ("personal-recording." + suffix)
                other.write_bytes(header)
                selected = call("select_video", bytes(other))["value"]
                assert selected["kind"] == suffix and selected["size"] == len(header)
                assert "source" not in selected
                assert not posts
                other.unlink()

            video = call("select_video", bytes(source))["value"]
            assert video["kind"] == "mp4" and video["size"] == len(data)
            video["source"] = str(source)
            report = dict(text="Playback stopped", kind="bug", reporter_name="", video=video,
                          meta=dict(version="1", build="1", os="macOS", os_version="14",
                                    source="test", arch="arm64", channel="preview"))
            request = json.dumps(dict(report=report)).encode()
            source.write_bytes(data[:-1] + b"x")
            assert "error" in call("submit", request)
            assert not posts and call("form")["value"]["draft"] is None
            source.write_bytes(data)
            token = call("submit", request)["retry_token"]
            source.unlink()
            state = (directory / "feedback-test.json").read_bytes()
            assert bytes(source) not in state and len(state) < 4096
            draft = call("form")["value"]["draft"]
            assert draft["token"] == token and "source" not in draft["report"]["video"]
            retry = call("submit", json.dumps(draft).encode())["retry_token"]
            assert len(posts) == 2 and retry != token
            for fields in posts:
                part = fields["video"]
                assert part.get_filename() == "video.mp4"
                assert part.get_content_type() == "video/mp4"
                assert part.get_payload(decode=True) == data
            assert posts[0]["report_id"].get_payload() == posts[1]["report_id"].get_payload()
            assert "error" in call("detach_video", token.encode())
            current = call("detach_video", retry.encode())["value"]
            assert not list(directory.glob("feedback-test.video-*"))
            updated = call("form")["value"]["draft"]
            assert updated["token"] == current and "video" not in updated["report"]
            assert updated["report"]["text"] == report["text"]
            assert call("discard", current.encode())["value"]
            assert call("form")["value"]["draft"] is None
            assert not (directory / "feedback.json").exists()
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        verify(sys.argv[1], Path(scratch))
    print("Private video ABI, changed file, lost response, retry and removal passed")
