#!/usr/bin/env python3
"""Behavioral checks for the history verification runner and its Jellyfin fixture."""
from http.client import HTTPConnection, HTTPResponse
import importlib.util
import json
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "verify-macos-local.py"
spec = importlib.util.spec_from_file_location("verify_macos_local", SCRIPT)
verifier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verifier)


class HistoryEvidenceTests(unittest.TestCase):
    def test_playback_info_explicitly_closes_before_the_video_range_probe(self):
        fixture = runpy.run_path(str(SCRIPT.with_name("verify-jellyfin-hover.py")))
        server = SimpleNamespace(fixture=({"RunTimeTicks": 300_000_000}, {}, b"", b""))
        client, peer = socket.socketpair()
        with client, peer:
            client.settimeout(2)
            request = f"GET /Items/{fixture['MOVIE']}/PlaybackInfo HTTP/1.1\r\nHost: localhost\r\n\r\n"
            client.sendall(request.encode("ascii"))
            client.shutdown(socket.SHUT_WR)
            fixture["Fixture"](peer, ("127.0.0.1", 0), server)
            with HTTPResponse(client) as response:
                response.begin()
                self.assertEqual(response.status, 200)
                self.assertEqual(json.loads(response.read())["MediaSources"][0]["Id"], fixture["EDITION"])
                self.assertEqual(response.getheader("Connection"), "close")

    def test_tools_timeout_fails_without_argv_and_preserves_trickplay_counts(self):
        spec = importlib.util.spec_from_file_location("hover", SCRIPT.with_name("verify-jellyfin-hover.py"))
        hover = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(hover)
        fixture = ({"RunTimeTicks": 300_000_000}, {}, b"sheet", b"")

        def timeout(port):
            path = f"/Videos/{hover.MOVIE}/Trickplay/160/0.jpg?mediaSourceId={hover.EDITION}"
            connection = HTTPConnection("127.0.0.1", port, timeout=2)
            try:
                connection.request("GET", path)
                self.assertEqual(connection.getresponse().read(), b"sheet")
            finally:
                connection.close()
            raise subprocess.TimeoutExpired(["private-app-path"], 150)

        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder)
            video = output / "Midnight.mp4"
            with patch.object(hover, "make_fixture", return_value=fixture), \
                    patch.object(hover, "chaptered_copy", return_value=video), \
                    self.assertRaisesRegex(ValueError, "^Jellyfin tools app timed out after 150s$"):
                hover.run_fixture(video, timeout, output=output)
            self.assertEqual(json.loads((output / "fixture-result.json").read_text()),
                             {"trickplay_requests": 1, "subtitle_requests": []})

    def test_private_results_must_hide_both_the_shelf_and_history(self):
        for scenario, name in [("welcome-private-and-drop", "private-drag-over"),
                               ("welcome-private-and-drop", "private-after-drop"),
                               ("history-privacy-retention", "private-history")]:
            point = {"name": name, "rows": [], "private_session": True}
            verifier.verify_history_checkpoints(scenario, [point])
            for wrong in [{"rows": ["earlier watch"]}, {"private_session": False}]:
                with self.subTest(name=name, wrong=wrong), self.assertRaises(ValueError):
                    verifier.verify_history_checkpoints(scenario, [{**point, **wrong}])

    def test_home_keeps_a_finished_video_ahead_of_an_older_resume(self):
        first = {"title": "Episode 3", "state": "progress", "available": True}
        second = {**first, "title": "Dark fallback"}
        finished = {**first, "title": "Finished", "state": "finished"}
        older = {**first, "title": "Episode 2"}
        point = {"name": "shelf", "surface": "continue-watching", "rows": [first, second, finished]}
        verifier.verify_history_checkpoints("welcome-resume-shelf", [point])
        for wrong in ([first, second, older], [finished, first, second],
                      [first, second, {**finished, "state": "progress"}],
                      [first, second, {**finished, "available": False}]):
            with self.subTest(rows=wrong), self.assertRaises(ValueError):
                verifier.verify_history_checkpoints("welcome-resume-shelf", [{**point, "rows": wrong}])

    def test_history_keeps_finished_and_unavailable_videos(self):
        rows = [{"title": title, "state": "progress", "available": True}
                for title in ["Episode 3", "Dark fallback", "Finished", "Missing episode"]]
        rows[2]["state"] = "finished"
        rows[3]["available"] = False
        point = {"name": "history", "surface": "history", "rows": rows}
        verifier.verify_history_checkpoints("history-page", [point])
        rows[3]["available"] = True
        with self.assertRaises(ValueError):
            verifier.verify_history_checkpoints("history-page", [point])


if __name__ == "__main__":
    unittest.main()
