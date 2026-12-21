"""Run against a built okp-ffi library with only a loopback feedback service."""
import ctypes as c
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import secrets
import sys
import tempfile
import threading
import time
import uuid


def verify(library, directory):
    lib = c.CDLL(str(Path(library).resolve()))
    lib.okp_feedback_free.argtypes = [c.c_void_p]
    lib.okp_feedback_free.restype = None
    report_id, ticket = str(uuid.uuid4()), secrets.token_hex(32)
    initial = dict(issue_number=17, state="received", revision=0)
    available = dict(issue_number=17, state="available", revision=2, version="1.2.3")
    returned = dict(available, state="returned", revision=3)
    file = Path(directory) / "feedback-test.json"
    file.write_text(json.dumps(dict(
        reporter_name="", draft=None, install_id=str(uuid.uuid4()),
        history=[dict(report_id=report_id, ticket=ticket, created=int(time.time()), progress=initial)]
    )))
    calls = []

    def call(name, *args):
        fn = getattr(lib, "okp_feedback_" + name)
        fn.argtypes = [c.c_char_p, c.c_uint16, *(type(arg) for arg in args)]
        fn.restype = c.c_void_p
        ptr = fn(directory.encode(), server.server_port, *args)
        assert ptr
        try:
            raw = c.string_at(ptr).decode()
            assert ticket not in raw and report_id not in raw
            return json.loads(raw)
        finally:
            lib.okp_feedback_free(ptr)

    class Service(BaseHTTPRequestHandler):
        def do_POST(self):
            assert self.path == "/api/feedback/ok-player/progress"
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body.pop("ticket") == ticket and body.pop("report_id") == report_id
            calls.append(body)
            if len(calls) == 3:
                # Forget from another window while a valid refresh is in flight.
                assert call("forget", c.c_uint64(17)) == {"value": True}
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(available if len(calls) == 1 else returned).encode())

        def log_message(self, *_):
            pass

    with HTTPServer(("127.0.0.1", 0), Service) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            issue = c.c_uint64(17)
            assert call("form")["value"]["history"] == [initial]
            assert "error" in call("refresh", c.c_uint64(18))
            assert call("release_notices") == {"value": [available]}
            # A hidden window has not presented anything. Reopening recovers
            # the notice without another request or a new receipt.
            assert call("release_notices") == {"value": [available]}
            notices = c.c_char_p(json.dumps([available]).encode())
            assert call("releases_seen", notices) == {"value": True}
            assert call("release_notices") == {"value": []}
            shown = c.c_char_p(json.dumps(available).encode())
            assert call("answer", shown, c.c_bool(False)) == {"value": returned}
            assert "error" in call("answer", shown, c.c_bool(True))
            assert "error" in call("refresh", issue)
            assert call("form")["value"]["history"] == []
            assert call("release_notices") == {"value": []}
            assert ticket not in file.read_text() and report_id not in file.read_text()
            assert not (Path(directory) / "feedback.json").exists()
            assert calls == [dict(action="status"),
                             dict(action="returned", revision=2, version="1.2.3"),
                             dict(action="status")]
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        verify(sys.argv[1], scratch)
    print("Feedback ABI, release binding and concurrent deletion passed")
